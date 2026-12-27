# Architecture Document

NextFiler adopts **Clean Architecture** and keeps the parts that depend on the Win32 API localized. This document describes the responsibilities and dependencies of each layer.

---

## 1. Coding Conventions

For coding conventions, Git workflow rules and CI workflows, see the [Developer Guide](development/guide.md).

---

## 2. Layer Structure

```mermaid
graph TB
    subgraph Presentation["Presentation layer (UI)"]
        Windows["windows/"]
        Components["components/ + itemviews/"]
        Dialogs["dialogs/"]
        Keyboard["keyboard/"]
    end

    subgraph Application["Application layer (use cases)"]
        Navigator["navigator.rs (FileSystemRouter / SchemeProvider registry)"]
        JobManager["job_manager.rs"]
        HistoryManager["history_manager.rs"]
    end

    subgraph Domain["Domain layer (business logic)"]
        FileSystem["file_system.rs (FileSystem + capability traits)"]
        Watcher["watcher.rs (WatchableFileSystem)"]
        VirtualPath["virtual_path.rs"]
        ArchiveProvider["archive_provider.rs"]
        Config["config.rs"]
        AppError["error.rs"]
    end

    subgraph Infrastructure["Infrastructure layer (external dependencies)"]
        LocalFileSystem["local_filesystem.rs"]
        ArchiveFileSystem["archive_filesystem.rs + *_provider.rs"]
        CloudFileSystem["rest_cloud_filesystem / graph_filesystem (5 cloud services)"]
        ConnectionFileSystem["connection_filesystem.rs (SFTP / FTP) / webdav_filesystem.rs / s3_filesystem/ / seafile_filesystem/ / mega_filesystem/ / wpd_filesystem/"]
        ShellFileSystem["shell_filesystem.rs (+ smb_filesystem.rs only manages connections)"]
        PseudoFileSystem["*_root_filesystem.rs / search_filesystem.rs (pseudo file systems)"]
        Auth["auth.rs (DPAPI / OAuth)"]
        ConfigRepo["config_repository.rs"]
        I18n["i18n.rs"]
    end

    Presentation --> Application
    Application --> Domain
    Infrastructure --> Domain
    Presentation --> Infrastructure
```

### Directory structure in detail

> Because there are many files, the tree shows mainly the major modules; test-only submodules and
> finely split sub-files are listed together by directory.

```text
src/
├── application/                    # Application layer
│   ├── archive_encoding.rs        # Specifying the file-name encoding of archives (#1502)
│   ├── archive_password.rs        # Passwords of encrypted archives (held per archive, #1397)
│   ├── auth_service.rs            # Use case for the OAuth authentication flow and token management
│   ├── auth_services.rs           # Store mapping a service kind to its AuthService
│   ├── batch_rename.rs            # Headless core of batch rename (applying rules, detecting collisions)
│   ├── bulk_create.rs             # Creating files in bulk (building numbered names and the pre-creation check, #2678)
│   ├── checksum_file.rs           # Formatting and parsing checksum files (`.sha256` etc., #1391)
│   ├── connection_manager_service.rs # Use case that bundles the saved connections of connection file systems (#1329)
│   ├── copy_verify.rs             # Verification after a copy (checking the file actually written, #1387)
│   ├── duplicate_finder.rs        # Staged comparison for finding duplicate files (#879)
│   ├── file_hash.rs               # Computing file content hashes and matching them to expected values (#643)
│   ├── file_signature.rs          # Types for the result of verifying a digital signature (Authenticode) and the request entry (#1240)
│   ├── file_split.rs              # Splitting and joining files (#868)
│   ├── file_type_summary.rs       # File type summary (breakdown by extension, #1467)
│   ├── folder_compare.rs          # Folder comparison between the two panes
│   ├── folder_size.rs             # On-demand computation of folder sizes (#39)
│   ├── folder_size_cache.rs       # Persistent cache of folder sizes (#1415)
│   ├── folder_sync.rs             # Folder sync (recursive walk and turning differences into transfers)
│   ├── history_manager.rs         # Managing and persisting history (back/forward)
│   ├── home_model.rs              # Building the cards laid out on the Home screen (`home://`, #681)
│   ├── icon_tuning.rs             # Resolving the responsiveness tuning of icon retrieval (#1374)
│   ├── incremental_matcher.rs     # Matching rules of incremental search (#864 / #1469)
│   ├── item_condition.rs          # Matching name + metadata conditions (shared by the instant filter and tag auto-assignment rules)
│   ├── image_rotate.rs            # Types and rules for rotating the image file itself (lossless check, EXIF orientation, #2016)
│   ├── item_model.rs              # Item model for the list view (ItemModel)
│   ├── item_model/                # grouping (headings and collapsing of the group display)
│   ├── job_manager.rs             # Managing file operation jobs (JobManager)
│   ├── job_manager/               # jobs (FileJob implementation per operation) / scheduler (Exclusive key reservation) /
│   │                              #   checksum_jobs / text_convert_jobs / image_rotate_jobs / diff_fetch / edit_write_back /
│   │                              #   flatten_descend / same_name / transfer_timestamps / probe_progress
│   ├── job_manager_test/          # Tests of JobManager (cross-FS, conflict resolution, etc.)
│   ├── jump_list.rs               # Building the two categories shown in the Jump List (#799)
│   ├── launch_rules.rs            # The table of "which file name is opened with which prefix" (#1384 / #1358 / #1919)
│   ├── list_export.rs             # Formatting the CSV/TSV export of the list (#1366)
│   ├── location_alias.rs          # Expansion rules of folder aliases in location input (`/name` `/$label` `~`, #1461)
│   ├── mark_pattern.rs            # Input format (switches) of pattern marks. Parsing regular expressions is delegated to NameMatcher
│   ├── migemo.rs                  # The dictionary and query expansion of migemo (romaji search, #864)
│   ├── migemo/                    # candidates / dictionary
│   ├── name_sort.rs               # Natural-order sort rules for file names (#1357)
│   ├── nav_sync.rs                # Pure logic of the continuous path sync mode (linking both panes, #1432)
│   ├── navigator.rs               # The navigation logic itself
│   ├── navigator/                 # filesystem_router / scheme_provider / scheme_registry /
│   │                              #   path_resolver / cloud_file_systems / ancestry /
│   │                              #   navigation_history / sharing_url_resolver / item_location
│   ├── operation_log.rs           # Types of the persistent operation log (target, origin, outcome, one entry, #1449)
│   ├── overlay_provider.rs        # The provider of item state overlays (#479)
│   ├── pinned_folder_manager.rs   # Managing the list of pins in the "Pinned" section
│   ├── preview.rs                 # Abstraction layer of the preview rendering foundation (Win32-independent)
│   ├── preview_exclusion.rs       # Exclusion patterns that stop the automatic loading of previews (#1471)
│   ├── registered_folder_manager.rs # Managing bookmarks
│   ├── remote_edit.rs             # Deciding on edit sessions of remote files (#1458)
│   ├── removable_drives.rs        # State of removable drives (pure state holding the letters being ejected, #1495)
│   ├── rename_tokens.rs           # Tokens inserted into the replacement string of batch rename (#2573 / #1370)
│   ├── roles_updater.rs           # Updating the resolution of roles (icons etc.) in the visible range
│   ├── smart_paste.rs             # Pure logic of smart paste (building the created name, turning text into bytes, interpreting CF_DIB and converting it to PNG, #1367)
│   ├── smb_connection_service.rs  # Use case of SMB connections
│   ├── source_spool.rs            # Reading the source fully into a temporary file (for file systems that cannot write until the read is closed. #2796 / #2800)
│   ├── subtree_mask.rs            # Mask matching on the job side (retention scope; conditional copy / move / delete, #2577)
│   ├── tab_decoration_manager.rs  # Holding tab decorations (color, name) in memory (#1437)
│   ├── tag_follow.rs              # Making tags follow file operations (#1319)
│   ├── tag_manager.rs             # Holding file tags in memory and answering queries (the implementation of `TagStore`, #641 / #1317)
│   ├── tag_rule.rs                # Automatic tag assignment rules (#1455)
│   ├── text_convert.rs            # Detecting and bulk-converting the character encoding and line endings of text (#1369)
│   ├── transfer_rate.rs           # Estimating the transfer rate and remaining time of file operations (#904)
│   ├── tree_item_model.rs         # Item model for the tree view
│   ├── unique_name.rs             # Resolving unique names of generated items (`New File (2)` etc.)
│   ├── update_check_service.rs    # Deciding when to run the update check and judging its result (#803)
│   ├── viewer_rules.rs            # Resolving the per-extension dispatch of `V` (view, #1384)
│   ├── visibility_filter.rs       # The entry that applies the visibility filter during enumeration (hidden attribute, always-hidden patterns, #835 / #1457)
│   ├── watch_tuning.rs            # Resolving the tuning settings of directory watching (#1375)
│   └── web_open.rs                # Dispatching whether a cloud item opens in Office or in the browser
├── domain/                         # Domain layer
│   ├── acl.rs                     # Handling of access rights (ACLs) after a transfer (#1583)
│   ├── archive_format.rs          # Archive formats that can be created (#866)
│   ├── archive_identity.rs        # Identity of an archive (physical root + component sequence, #1972)
│   ├── archive_provider.rs        # The ArchiveProvider trait, ArchiveEntry, extension detection
│   ├── auth.rs                    # Authentication-related domain models
│   ├── bulk_dir_spec.rs           # Interpreting the input of bulk folder creation (#1365)
│   ├── cloud_web_url.rs           # Converting a cloud item to a Web URL for the browser
│   ├── config.rs                  # The settings data model
│   ├── confirm_policy.rs          # Operation confirmation policy (where to stop and ask, #1484)
│   ├── connection_profile.rs      # Connection profiles (SFTP/FTP/WebDAV) and the persistence trait
│   ├── connection_provider.rs     # Trait that separates out the protocol-specific points of connection file systems
│   ├── connection_registry.rs     # Abstraction managing the saved connections of connection file systems (#1329)
│   ├── credential.rs              # The credentials model (Credential) and the CredentialStore trait
│   ├── diff_target.rs             # Choosing the targets of "Compare with diff tool" (#1382)
│   ├── drop_target.rs             # Deciding whether a drop is allowed (shared by drag and drop and menu operations)
│   ├── error.rs                   # AppError, the unified error type
│   ├── exclude_patterns.rs        # Patterns excluded from copy/move (#1406)
│   ├── file_name.rs               # Rules for splitting file names (the boundary between stem and extension)
│   ├── file_system.rs             # The FileSystem trait, the capability traits, and core data types such as FileItem
│   ├── file_type_group.rs         # Single definition of the extension groups (executable / archive / image / video / audio / document)
│   ├── finish_action.rs           # Action on job completion (#1460)
│   ├── fs_boundary_path.rs        # Convention for joining child names onto FS boundary paths
│   ├── fs_resolver.rs             # The entry that resolves a location to a FileSystem (LocationFileSystemResolver)
│   ├── google_export.rs           # Table of export formats for Google Docs and similar (#1874 / #1885)
│   ├── internet_shortcut.rs       # Interpreting `.url` (the pure part)
│   ├── item_metadata.rs           # Model of item metadata (EXIF, audio tags, page count, etc., #1385)
│   ├── job_ui.rs                  # Abstraction of job-to-UI notification
│   ├── jump_list.rs               # The item model of the Jump List and the public abstraction (#799)
│   ├── link.rs                    # The kinds of link creation (LinkMode / LinkKind), relative path computation, and what an existing link and its named streams tell (LinkInfo, #3373 / #3374)
│   ├── live_search.rs             # Following watch events in the search result list (#2250)
│   ├── log_url.rs                 # Shortening the URLs in the log (#3487)
│   ├── mouse_gesture.rs           # Pure logic of mouse gestures (#1436)
│   ├── name_matcher.rs            # Matching rules for display names (shared by the instant filter, bulk pattern marking and search terms)
│   ├── named_presets.rs           # Conventions for named lists of saved entries (shared by batch rename and pattern marks)
│   ├── office_uri.rs              # Building Office URI schemes (`ms-excel:` etc.)
│   ├── overlay_state.rs           # The meaning of item state overlays (#479)
│   ├── path_patterns.rs           # Matching wildcard patterns that point at locations (#1375 / #1471)
│   ├── rename_assist.rs           # Aids for the single-item rename dialog (name formatting, selection range, #2676)
│   ├── romaji.rs                  # Converting romaji to hiragana readings (migemo search, #864)
│   ├── search_backend.rs          # The provider registry of search backends
│   ├── shell_new.rs               # The model of "New" templates
│   ├── shortcut.rs                # Abstraction of resolving the targets of `.lnk` / `.url`
│   ├── split_size.rs              # Size specification of file splitting and the naming convention of parts (#868)
│   ├── suspicious_name.rs         # Detecting file names meant to deceive (#1372)
│   ├── sync_status.rs             # Sync state of one item in cloud storage (#1105)
│   ├── tag.rs                     # The file tag model (Tag / TagId / TagColor) and TagStore
│   ├── timestamp_shift.rs         # Relative shifting of timestamps (#1465)
│   ├── timestamp_tolerance.rs     # Tolerance for modification times (#1485)
│   ├── update_check.rs            # Version comparison of the update check and the abstraction of its source (#803)
│   ├── user_command.rs            # Argument templates of user-defined external commands (#867)
│   ├── virtual_path.rs            # The unified path type for physical / archive / cloud (the type itself)
│   ├── virtual_path/              # parser / ops / display / url_normalizer / search_query / wsl /
│   │                              #   location_key / metadata_condition / unc / remote_scheme / tests
│   ├── visibility_filter.rs       # Rules of visibility during enumeration (hidden attribute, always-hidden patterns, #835 / #1457)
│   ├── watcher.rs                 # The capability abstraction of change watching (WatchableFileSystem)
│   ├── wildcard.rs                # Common conversion from wildcard patterns to regular expressions
│   └── zone_identifier.rs         # The meaning given to Mark of the Web (URL security zone, #1373)
├── infrastructure/                 # Infrastructure layer
│   ├── local_filesystem.rs        # LocalFileSystem itself
│   ├── local_filesystem/          # query / crud / link / transfer / archive / archive_source / validation /
│   │                              #   progress_sink / shell_action / win32_error_codes / acl / ntfs_attributes /
│   │                              #   resource_key / write_denied / total_bytes / unbuffered_read / sparse /
│   │                              #   extract_output / fat_limit / elevation_probe / tests
│   ├── archive_filesystem.rs      # Archive FS implementation (only ZIP among physical archives is writable. + writable)
│   ├── archive_wiring.rs          # Wires per-archive values (encoding, key) to the provider (#1972)
│   ├── zip_provider.rs            # ZIP format
│   ├── zip_edit.rs                # Edit synthesizer for ZIP archives (#1477. Entries left untouched are copied as their original byte ranges)
│   ├── rar_provider.rs            # RAR format
│   ├── sevenz_provider.rs         # 7z format
│   ├── tar_provider.rs            # tar family (.tar / .tar.gz / .tar.bz2 / .tar.xz, etc.)
│   ├── gz_provider.rs             # gz / bz2 single entry
│   ├── xz_provider.rs             # xz single entry
│   ├── zst_provider.rs            # zstd single entry
│   ├── lz4_provider.rs            # lz4 single entry
│   ├── cab_provider.rs            # CAB format
│   ├── iso_provider.rs            # ISO image
│   ├── lzh_provider.rs            # LZH / LHA format
│   ├── cloud_primitives.rs        # Primitives shared by cloud file systems (streaming download, etc.)
│   ├── rest_cloud_filesystem.rs   # Common foundation of the three simple REST services (RestCloudFileSystem + CloudProvider)
│   ├── graph_filesystem.rs        # Common foundation of the Graph twins (+ download / upload / writer)
│   ├── sharepoint_filesystem.rs   # SharePoint-specific points (+ models / sharing / tests)
│   ├── onedrive_filesystem.rs     # OneDrive-specific points (+ tests)
│   ├── google_drive_filesystem.rs # Google Drive-specific points (+ models/provider/reader/writer)
│   ├── dropbox_filesystem.rs      # Dropbox-specific points (+ models/provider/reader/writer)
│   ├── box_filesystem.rs          # Box-specific points (+ models/provider/reader/writer)
│   ├── pcloud_filesystem.rs       # pCloud-specific points (+ models/provider/reader/writer)
│   ├── connection_filesystem.rs   # Common foundation of connection (non-HTTP) file systems (+ pool / mock)
│   ├── sftp_filesystem.rs         # SFTP FS (+ session/transfer/host_key/repository, etc.)
│   ├── ftp_filesystem.rs          # FTP/FTPS FS (+ session/transfer/repository, etc.)
│   ├── webdav_filesystem.rs       # WebDAV FS, independent implementation (+ client/propfind/digest/transfer, etc.)
│   ├── s3_filesystem.rs           # S3 / S3-compatible FS, independent implementation (#407. + client/sigv4/xml/transfer/connections/repository, etc.)
│   ├── seafile_filesystem.rs      # Seafile FS, independent implementation (#2537. + client/transfer/connections/repository, etc.)
│   ├── mega_filesystem.rs         # MEGA FS, independent implementation (#2536. + crypto/hashcash/client/tree/path/transfer/connections/repository, etc.)
│   ├── wpd_filesystem.rs          # WPD (MTP/PTP) device FS (#1401. Rides on ConnectionFileSystem ③. + com/object_tree/provider/transfer/devices)
│   ├── devices_root_filesystem.rs # Pseudo file system supplying the children of the "Devices" section (`devices://`) (the connected WPD devices)
│   ├── smb_filesystem.rs          # Connection management of SMB shares (+ connection.rs). Not an FS implementation
│   ├── server_share_filesystem.rs # Pseudo file system supplying the share list of a server-only UNC (`\\HOST`) (#1489)
│   ├── shell_filesystem.rs        # Shell namespace (Recycle Bin, etc.)
│   ├── search_filesystem.rs       # Pseudo file system supplying search results (`search://`)
│   ├── everything_search.rs       # Uses voidtools Everything as the external index of search (#651. + ipc/syntax/coverage)
│   ├── tag_aggregate_filesystem.rs # Pseudo file system supplying the cross-cutting aggregation of tags (`tag://{id}`)
│   ├── unresolved_filesystem.rs   # Filler FS for a location that is not resolved yet (#1802)
│   ├── section_root_filesystem.rs # Common implementation of section pseudo roots
│   ├── drives_root_filesystem.rs / cloud_root_filesystem.rs / pinned_root_filesystem.rs /
│   │   synced_folders_filesystem.rs / home_root_filesystem.rs /
│   │   wsl_root_filesystem.rs     #   Supplying the children of each section (`drives://` etc.)
│   ├── onedrive_root_filesystem.rs / sharepoint_root_filesystem.rs # Pseudo file systems for the cloud top level and sites
│   ├── recent_files.rs            # "Recent files" on the Home screen (resolving the `.lnk` files of the Recent folder)
│   ├── auth.rs                    # Authentication foundation (+ auth/dpapi_token_storage / oauth_token_provider /
│   │                              #   oauth_callback_page / dpapi_secret_store)
│   ├── credential.rs              # Persistence of credentials and connection profiles (+ the implementations under credential/)
│   ├── dpapi_crypto.rs            # DPAPI encryption primitives
│   ├── cert_tofu.rs               # TOFU verification and persistence of TLS certificates (FTPS / `davs://`)
│   ├── chunk_uploader.rs          # Chunked upload
│   ├── upload_config.rs           # Chunked upload settings
│   ├── directory_watcher.rs       # Watching external changes of local folders
│   ├── volume_labels.rs           # Volume labels (`/$label`, #1461) and file system name (#3378) of local drives
│   ├── http_client.rs             # Common foundation of the HTTP client
│   ├── graph_api_utils.rs         # Microsoft Graph API utilities
│   ├── transfer_utils.rs          # Cross-FS transfer utilities
│   ├── fs_boundary.rs             # Assertion of the path-calling convention at connection FS boundaries
│   ├── temp_spill.rs              # Common handling that writes the contents of a virtual FS item to a temporary file
│   ├── async_utils.rs             # Async helpers (bridging async to a synchronous contract)
│   ├── com_scope.rs               # RAII guard for COM apartment initialization
│   ├── dll_search.rs              # Restricting the process-wide DLL search to System32 (#3216)
│   ├── zip_utils.rs               # Utilities shared by the browsing and extracting sides of ZIP (typing key errors, password candidates, decoding and normalizing entry names, time conversion)
│   ├── code_page.rs               # Decoding byte sequences by Windows code page (#1502 / #1633)
│   ├── dos_time.rs                # Converting MS-DOS date and time (ZIP / RAR / CAB / LZH)
│   ├── preview_resolver.rs        # Native preview resolution (WIC / IPreviewHandler)
│   ├── wic_image.rs               # Shared image decoding through WIC (previews and thumbnails)
│   ├── image_rotate.rs            # Rotates an image file with WIC and writes it back (#2016)
│   ├── replace_file.rs            # Atomically replaces an existing file with the contents of a temporary file (ReplaceFileW. Archive editing and image rotation)
│   ├── thumbnail.rs               # Thumbnail generation (IShellItemImageFactory)
│   ├── system_icon.rs             # Resolving icon indexes of the system image list
│   ├── google_drive_icons.rs      # Icons of Google-native Drive files fetched from Drive's icon host, with a disk cache (#3067)
│   ├── item_metadata.rs           # Reading item metadata (EXIF, audio tags, etc.) and its resolution backend (#1385)
│   ├── sync_status.rs             # Resolution backend of cloud sync state (#1105)
│   ├── overlay.rs / overlay/      # Concrete implementations of the providers of item state overlays (#479. + git_status)
│   ├── shortcut.rs / internet_shortcut.rs # Implementations that resolve `.lnk` / `.url`
│   ├── shell_new.rs               # Enumerating and generating "New" templates
│   ├── external_open.rs           # Opening a URI in an external app / the default browser
│   ├── external_app_launch.rs     # Launching through external apps registered in settings (viewer, editor) (#855 / #1490)
│   ├── explorer_launch.rs         # Opening the current folder in Explorer (#1360)
│   ├── terminal_launch.rs         # Launching a terminal (follows the OS default terminal app)
│   ├── user_command_launch.rs     # Launching user-defined external commands (#867)
│   ├── process_launch.rs          # Common part of launching external processes
│   ├── process_exit_wait.rs       # Waiting for a launched external process to exit (#1458)
│   ├── diff_tool.rs               # Detecting and launching the external diff tool (#1382)
│   ├── diff_temp.rs               # Temporary storage for remote files handed to the diff tool (#1382)
│   ├── elevation_trust.rs         # DACL check of whether a path may be launched as administrator (#1360)
│   ├── authenticode.rs            # Verifying Authenticode signatures (`WinVerifyTrust`, #1240)
│   ├── zone_identifier.rs         # Reading, writing and deleting `Zone.Identifier` (Mark of the Web, #1373, #2896)
│   ├── restart_manager.rs         # Querying the processes that hold a file (Restart Manager, #1348)
│   ├── power.rs                   # Power operations (sleep / hibernate / shutdown, #1460)
│   ├── startup_registration.rs    # Automatic start at sign-in (startup registration, #1441)
│   ├── explorer_verb.rs           # "Open with NextFiler" in the Explorer context menu (HKCU shell verb, #1398)
│   ├── keyboard_layout.rs         # Determining the installed keyboard layout (#1529)
│   ├── jump_list.rs               # Registering the taskbar Jump List (#799)
│   ├── registry.rs                # Shared wrapper for reading the Windows registry
│   ├── single_instance.rs         # Single instance + named-pipe IPC (+ pipe / protocol / exe_folder)
│   ├── app_paths.rs               # Where the app's data files (`config.toml` etc.) live; `user_data_dir()` is the separate per-user folder (`%APPDATA%\nextfiler`, overridable by `NEXTFILER_USER_DATA_DIR`)
│   ├── config_repository.rs / config_migration.rs # Reading and writing config.toml, schema migration
│   ├── tag_repository.rs          # Persistence of file tags (`tags.toml`)
│   ├── tab_set_repository.rs      # Persistence of tab sets (`tab_sets.toml`)
│   ├── json_file.rs               # Reading and writing the JSON stores (`known_hosts.json`, trusted certificates, connection profiles) without losing a corrupt original (#2875)
│   ├── fingerprint_store.rs       # The store shared by known_hosts and the trusted certificates: a record reaches memory only after the file write succeeded, and a trust that could not be saved lives in a separate session-only slot that is never written to the file (#2876)
│   ├── folder_size_cache_repository.rs # Reading and writing the persistent folder size cache (`folder_sizes.toml`)
│   ├── settings_archive.rs        # Exporting / importing the whole settings (zip + manifest)
│   ├── operation_log_repository.rs # Reading and writing the persistent operation log (`operation_log.jsonl`) and its writer thread (#1449)
│   ├── smb_connection_repository.rs # Persistence of SMB connection information
│   ├── github_release_source.rs   # `ReleaseSource` implementation that fetches the latest release from GitHub Releases (#803)
│   ├── migemo_dict_loader.rs      # Loading migemo dictionary files (#864)
│   ├── dos_device.rs              # Assigning drive letters (the equivalent of `subst`, #1414)
│   ├── network_drive.rs           # Assigning, disconnecting and querying network drives (#1378)
│   ├── network_path.rs            # I/O-free check of whether a path goes over the network (#1374)
│   ├── network_reachability.rs    # Reachability probe of network shares (#1376)
│   ├── known_network_hosts.rs     # Known SMB servers added to the "Network" folder (#2561)
│   ├── link_info.rs               # Reading the target of a link, the other names of a hard link and the named streams (#3373 / #3374)
│   ├── known_folder_names.rs      # Table from the real path of a known folder to its localized display name (#2320)
│   ├── device_eject.rs            # Request to safely remove a drive (#1495)
│   ├── path_identity.rs           # Identity check of paths that does not touch the file system
│   ├── win32_path.rs              # UTF-16 conversion when handing a path to Win32
│   ├── user_sid.rs                # User SID and session of the current process
│   ├── filetime_utils.rs          # File time utilities
│   └── i18n.rs                    # Internationalization (multi-language support)
├── presentation/                   # Presentation layer
│   ├── command_handler/           # Command dispatch
│   │   ├── auth_orchestrator.rs   # Orchestrating the authentication flow
│   │   ├── control.rs             # Application control commands
│   │   ├── file_ops.rs            # File operation commands
│   │   ├── navigation.rs          # Navigation commands
│   │   ├── network.rs             # Network/cloud connection commands
│   │   ├── tests.rs               # Command handler tests
│   │   └── view.rs                # View commands
│   ├── components/                # UI components
│   │   ├── address_bar.rs         # Address input bar
│   │   ├── breadcrumb_bar.rs      # Breadcrumb bar (+ event_handler/renderer/state)
│   │   ├── cloud_status_icons.rs  # Cloud connection state icons
│   │   ├── date_time_field.rs     # Date and time input field (owner-draw)
│   │   ├── drive_bar.rs           # Drive selection bar (+ event_handler/layout/renderer/state)
│   │   ├── folder_bar.rs          # Folder bar (the permanent bookmark bar #1431. + event_handler/renderer/state/accessible)
│   │   ├── home_view.rs           # Card view of the Home screen (`home://`) (+ event_handler/layout/renderer/state)
│   │   ├── info_tip.rs            # Info tip shown when hovering an item
│   │   ├── job_history.rs         # In-session history of completed jobs (#2020)
│   │   ├── job_list.rs            # Building the rows of the job list (#2019)
│   │   ├── menu.rs / menu_builder.rs # Menu bar
│   │   ├── notification_history.rs # History of toast notifications (#1411)
│   │   ├── operation_log.rs       # Building and searching the rows and details of the persistent operation log (#1449)
│   │   ├── omnibar.rs             # Mode definitions of the Omnibar (the unified input field)
│   │   ├── pane.rs                # Pane management
│   │   ├── path_completion.rs / path_completion_session.rs # Rules and state machine of subfolder completion in path input (#1377 / #2317)
│   │   ├── scheme_completion.rs   # Rules of the remote scheme input aid in path editing (#1493)
│   │   ├── popup_menu.rs          # Owner-draw popup menu in the Windows 11 style (+ popup_menu/)
│   │   ├── preview_host.rs        # Preview rendering host (+ handler_session: the IPreviewHandler worker)
│   │   ├── specs.rs               # View operation traits and DPI-aware size constants
│   │   ├── split_drop_overlay.rs  # Translucent marker showing the extent of the new pane while a tab is carried to the right edge (#1497)
│   │   ├── status_bar.rs          # Status bar
│   │   ├── tab_control.rs         # Tab control (+ event_handler/renderer/state)
│   │   ├── toast_notification.rs  # Toast notifications
│   │   ├── toolbar.rs             # Command bar (+ commands/event_handler/renderer/state)
│   │   ├── tooltip.rs             # Per-rectangle tooltips
│   │   ├── undo_history.rs        # Row model of the undo history list (#1463)
│   │   └── view_factory.rs        # View creation factory
│   ├── itemviews/                 # Unified owner-draw view foundation
│   │   ├── item_list_view.rs      # ItemListView itself (both list and tree modes)
│   │   ├── item_list_view/        # renderer / input / dnd / inline_edit / node_ops /
│   │   │                          #   placeholder / ports / selection_ops / view_ops /
│   │   │                          #   accessible / uia / auto_hide / autofit / gesture / group_focus /
│   │   │                          #   label_layout / rubber_band / scroll_markers / search_highlight
│   │   ├── columns.rs             # Column registry (the ColumnDef table)
│   │   ├── controller.rs          # Input and state control
│   │   ├── layouter.rs            # Row and column layout computation (+ layouter/grid_groups)
│   │   ├── file_colors.rs         # Coloring by extension, dimming of hidden files, warning color for deceptive names
│   │   ├── overlay_badges.rs      # Resolving the colors of item state overlays and reflecting them in rows
│   │   ├── tag_badges.rs          # Resolving the colors of file tags and reflecting them in rows
│   │   ├── selection_manager.rs   # Selection state management
│   │   ├── clipboard.rs           # Clipboard integration (+ file_group / path_text)
│   │   ├── drag_source.rs / external_drop_target.rs # Sending out and receiving drag and drop
│   │   ├── virtual_data_object.rs # Delayed-rendering drag from a virtual FS (+ collect, mark_streams, receiver, zone)
│   │   ├── shell_binding.rs / shell_context_menu.rs # Shell COM integration and the context menu
│   │   └── thumbnail_cache.rs     # LRU thumbnail cache on the view side
│   ├── panels/                    # Common base of sidebar panels
│   │   ├── address_bar_panel.rs   # Address bar panel
│   │   └── tree_view_panel.rs     # Tree view panel
│   ├── dialogs/                   # Dialogs
│   │   ├── auth_dialog.rs         # Authentication dialog
│   │   ├── about_dialog.rs / shortcut_help_dialog.rs # About, and the list of shortcuts (cheat sheet)
│   │   ├── cloud_connections_dialog.rs / cloud_connection_edit_dialog.rs # Managing the cloud bookmarks
│   │   ├── sharepoint_site_dialog.rs # Entering a SharePoint site
│   │   ├── smb_connect_dialog.rs / smb_connections_dialog.rs # SMB connections
│   │   ├── sftp_connect_dialog.rs / ftp_connect_dialog.rs / webdav_connect_dialog.rs # Connection file systems
│   │   ├── s3_connect_dialog.rs / seafile_connect_dialog.rs / mega_connect_dialog.rs # Connection input for S3 / Seafile / MEGA
│   │   ├── connections_dialog.rs / connect_flow.rs # Managing connection file system connections (#1329) and the connection establishing flow
│   │   ├── archive_password_dialog.rs # Entering the password of an encrypted archive
│   │   ├── bulk_create_dialog.rs / text_convert_dialog.rs # Bulk file creation, bulk conversion of character encoding / line endings
│   │   ├── checksum_create_dialog.rs / checksum_verify_dialog.rs / file_verify_dialog.rs # Checksums and file verification
│   │   ├── duplicate_dialog.rs / duplicate_options_dialog.rs # Duplicate file search
│   │   ├── exclude_pattern_dialog.rs / export_list_dialog.rs / file_type_summary_dialog.rs # Copy with exclusions, list export, type summary
│   │   ├── finish_action_countdown_dialog.rs # Countdown of the action on job completion
│   │   ├── job_list_dialog.rs / notification_history_dialog.rs / undo_history_dialog.rs / transfer_report_dialog.rs # Various histories and lists
│   │   ├── operation_log_dialog.rs # Operation log (search, details, export, #1449)
│   │   ├── keybinding_edit_dialog.rs / launch_rule_edit_dialog.rs / user_command_edit_dialog.rs # Editing one entry of a settings panel
│   │   ├── tag_manage_dialog.rs / tag_rules_dialog.rs # Managing tags and the automatic assignment rules
│   │   ├── path_completion_popup.rs / settings_transfer.rs # The candidate list of subfolder completion, and the flow of exporting / importing settings
│   │   ├── settings_dialog.rs     # Settings dialog (+ the panels under settings_dialog/category/)
│   │   ├── registered_folder_dialog.rs # Editing bookmarks
│   │   ├── file_operation_dialog.rs  # Path input for copy/move/delete
│   │   ├── file_progress_dialog.rs   # Progress of file operations
│   │   ├── delete_confirm_dialog.rs / overwrite_confirm_dialog.rs # Confirmation dialogs
│   │   ├── batch_rename_dialog.rs # Batch rename
│   │   ├── folder_compare_dialog.rs / sync_preview_dialog.rs # Folder comparison and sync preview
│   │   ├── property_dialog.rs     # Displaying file properties
│   │   ├── timestamp_dialog.rs    # Changing timestamps
│   │   ├── control_builder.rs / dialog_helper.rs / dialog_theme.rs / handler.rs /
│   │   │   service.rs / layout_constants.rs / modal_parent.rs # Common foundation
│   ├── keyboard/                  # Keyboard input handling
│   │   ├── binding.rs             # The key binding table (BINDINGS. + parse / merge / keymap_draft)
│   │   ├── cheat_sheet.rs         # Content model of the list of shortcuts (cheat sheet)
│   │   ├── global_hotkey.rs       # Interpreting and validating the chord of the global hotkey
│   │   ├── constants.rs           # Key code constants
│   │   ├── handler.rs             # Key event handler (entry point)
│   │   ├── handlers/              # Handlers for global / list_view / tree_view / address_bar /
│   │   │                          #   command_input / filter_input / preview
│   │   ├── key_mapping.rs         # Mapping from key codes to constants
│   │   ├── navigation.rs / search.rs / tab_ops.rs # Key handling by category
│   ├── windows/                   # Window management
│   │   ├── main_window.rs         # The main window itself
│   │   ├── shared_services.rs     # Per-process shared services (#798)
│   │   ├── window_registry.rs     # Registry of the open windows (#798)
│   │   ├── ui_thread.rs           # OLE/GDI+ initialization and the message loop (#798)
│   │   ├── main_window/           # app_message / app_messages / input / layout / lifecycle / placement
│   │   ├── attention.rs           # Drawing attention when a job completes or input is awaited (#2669)
│   │   ├── finish_action.rs       # Reserving the action on job completion and the ledger of "in progress" (#1460)
│   │   ├── home_view_notify_handler.rs # Handling WM_NOTIFY from the Home view
│   │   ├── resident.rs            # Resident operation (task tray, global hotkey, #1441. + host / tray_menu)
│   │   ├── main_window_actions.rs / main_window_initializer.rs / main_window_layout.rs
│   │   ├── pane_layout.rs         # Pane layout (+ single / dual)
│   │   ├── file_operation_notifier.rs # File operation notifications
│   │   ├── job_ui_delegate.rs     # UI-side implementation of the JobUi trait
│   │   ├── listview_notify_handler.rs / treeview_notify_handler.rs # Notification handling
│   │   ├── window_state.rs        # The window state management itself
│   │   └── window_state/          # state / the various controllers / tab / search / tree, etc. (described later)
│   ├── command_handler.rs         # The command handler itself
│   ├── command_registry.rs        # The single registry of commands (shared by the menu and the command bar. + user_entries)
│   ├── accessibility.rs           # Common handling that exposes control names to assistive technology (#802. + accessibility/bar)
│   ├── motion.rs                  # Fluent motion (a short fade on hover, #682. + motion/window_fade)
│   ├── breadcrumb.rs              # Generating breadcrumb segments
│   ├── location_alias_sources.rs  # Suppliers that feed real-machine information (the list of bookmarks, known folders, volumes) into folder alias expansion
│   ├── components.rs / dialogs.rs / keyboard.rs / windows.rs / itemviews.rs / panels.rs # Module definitions
│   ├── constants.rs               # Constant definitions (layout, timers, etc.)
│   ├── dark_mode.rs               # Detecting and applying dark mode
│   ├── theme.rs                   # Theme management (colors. + color_tokens / typography)
│   ├── icon_helper.rs             # Getting file icons and the app icon (#2193)
│   ├── image_loader.rs            # Loading and drawing SVGs / images
│   ├── glyph_icon.rs              # Segoe Fluent Icons glyphs and custom icons (SVG) to HICON
│   ├── gdiplus.rs                 # Antialiased rounded-corner drawing with GDI+
│   ├── glass_buffer.rs            # 32bpp DIB back buffer on the Mica extended frame
│   ├── paint.rs                   # GDI helpers for translucent compositing
│   ├── text_draw.rs               # Common wrapper of `DrawTextW`
│   ├── text_ellipsis.rs           # Middle ellipsis that keeps the extension (truncating labels in the name column and the grid)
│   ├── error_notification.rs      # Error notifications
│   ├── key_event_filter.rs        # Filtering of key events
│   ├── keyboard_handler.rs        # Integration of keyboard handlers
│   ├── utils.rs                   # Presentation layer utilities
│   └── wheel.rs                   # Wheel rotation to scroll distance (Windows setting), carrying the rest over
├── tests/                          # Common test mocks
│   ├── mocks.rs                   # Mock module definitions
│   ├── mocks/                     # file_system_mock / archive_mock / service_mock /
│   │                              #   job_ui_mock / ui_mock / chunk_strategy_mock / cloud_auth_mock
│   └── (helpers)                  # modal_pump / wait / temp_files / recycle_bin / source / i18n /
│                                  #   zip_fixtures / links / long_paths / abnormal_names / crash_report and others
├── utils/windows.rs                # Common Win32 utilities
├── app_icon.rs                     # Generating and reading the app icon `.ico` (#2193)
├── third_party_licenses.rs         # License notices of the bundled third-party software (#1513)
├── bin/                            # gen_app_icon / gen_third_party_licenses (generator tools)
├── main.rs                         # Entry point
├── lib.rs                          # Library crate root
├── logging.rs                      # Log configuration and initialization (URLs are shortened, #3487), the panic hook (#2998)
├── application.rs / domain.rs / infrastructure.rs / presentation.rs / tests.rs / utils.rs # Module definitions of each layer
```

---

## 3. Responsibilities of Each Layer

### Domain layer (`src/domain/`)

**The business logic layer, made of pure Rust code. It has no external dependencies.**

| Module                | Responsibility                                                         |
| --------------------- | ---------------------------------------------------------------------- |
| `file_system.rs`      | Defines the `FileSystem` trait, the **capability traits** (described later), and core data types such as `FileItem` and `FileType` |
| `watcher.rs`          | The capability abstractions for change watching, `WatchableFileSystem` / `DirectoryWatch` (#693). Details: [`architecture/directory_watcher.md`](architecture/directory_watcher.md) |
| `virtual_path.rs`     | The `VirtualPath` type that handles physical paths, paths inside archives and cloud URLs uniformly (split into parser/ops/display/url_normalizer/search_query/wsl/location_key/metadata_condition/unc/remote_scheme under `virtual_path/`. `location_key` is the matching key that looks up per-location settings (#2302), `metadata_condition` is the metadata condition of search and the instant filter (#2572), `unc` tells server-only UNC paths (`\\HOST`) apart (#1489), and `remote_scheme` is the table of connection schemes that can be typed by hand (#1493)) |
| `archive_provider.rs` | The `ArchiveProvider` trait for archive operations, and extension detection |
| `file_name.rs`        | `split_stem_ext`, the single rule for "where the extension starts". Shared by extension preservation in batch rename (#43) and the middle ellipsis of labels in the name column and the grid (#1470 / #1554) |
| `search_backend.rs`   | The provider registry of search (`search://`) backends (#886)           |
| `fs_resolver.rs`      | `LocationFileSystemResolver`, the entry that resolves a location to a `FileSystem` (#652 / #1318 / #2138). A one-way trait that lets synthetic views (the start of a search, the items of a tag aggregation) and tag cleanup (per key, on a background thread) get back to the scheme registry of the application layer. It also has `resolve_location_unverified`, which has no guard checking existence (tag aggregation items and tag cleanup use this one; only the start of a search uses the guarded one, #2142). `ScopedLocationResolver`, which shares the FS of the same archive only within one walk (#2146), is also here |
| `tag.rs`              | The file tag (#641 / #1317) model `Tag` / `TagId` / `TagColor` and the holding entry `TagStore`. Details: [`specs/ui/tags.md`](specs/ui/tags.md) |
| `auth.rs`             | Authentication-related domain models (account kinds, tokens, etc.)      |
| `credential.rs` / `connection_profile.rs` | The credentials `Credential` and the connection profile `ConnectionProfile`, and their persistence traits (`CredentialStore` / `ConnectionProfileStore`) |
| `connection_provider.rs` | Trait that separates out the protocol-specific points of connection (non-HTTP) file systems (#890) |
| `shortcut.rs` / `internet_shortcut.rs` | Abstraction of resolving the targets of `.lnk` / `.url`, and the interpretation of `.url` (#1054 / #1055) |
| `log_url.rs` | Shortening the URLs in a log line, so that a sharing link is not kept in full. Applied to every line by `logging.rs` (#3487) |
| `office_uri.rs` / `cloud_web_url.rs` | Building Office URIs (`ms-excel:` etc.), and converting a cloud item to a Web URL for the browser (#857 / #858) |
| `shell_new.rs`        | The model of the shell's "New" templates (#884)                        |
| `link.rs`             | The kinds of link creation (`LinkMode`, which the user chooses, and `LinkKind`, which is requested of the FS), and the relative path computation for storing symbolic links in relative form (#1342). Also what an existing item tells about its links and named streams (`LinkInfo`, `NamedStreams`) and the trait that reads it (`LinkInfoReader`, #3373) |
| `drop_target.rs`      | Deciding whether a drop is allowed (shared by drag and drop and by copy/move through the menu) |
| `fs_boundary_path.rs` | Convention for joining a child name onto the directory path at an FS boundary (#1079) |
| `job_ui.rs`           | Trait that abstracts notification from jobs to the UI                  |
| `config.rs`           | Domain model of the settings data (`WindowConfig` etc.)                |
| `named_presets.rs`    | Conventions for named lists of saved entries (an empty name is not registered; a same-named entry is overwritten in place; the order is the saved order). The presets of batch rename (#1452) and pattern marks (#1487) share it while **their containers remain separate** |
| `name_matcher.rs` / `wildcard.rs` | The matching rules for display names (shared by the instant filter, bulk pattern marking and search terms; moved to domain in #2217) and the conversion from wildcards to regular expressions. The reader of the `m/…/` regular expression (#1444) is also in this one place |
| `acl.rs`              | Handling of access rights (ACLs) after a transfer (copy / move) (#1583). The default is to leave Windows' default as it is and not touch the security descriptor |
| `archive_format.rs`   | Archive formats that can be created (#866). Separately from the browsing-side `ArchiveProvider`, it decides the formats to write |
| `archive_identity.rs` | Identity of an archive (#1972). It expresses "which archive" by two things: the root that exists as a physical file, and the component sequence that walks inside it |
| `bulk_dir_spec.rs`    | Interpreting the input of bulk folder creation (#1365). A group of pure functions that extracts the sequence of folder hierarchies to create from a single input field |
| `confirm_policy.rs`   | Operation confirmation policy (#1484). The form in which "where to stop and ask" is resolved from the settings |
| `connection_registry.rs` | Abstraction managing the saved connections of connection file systems (#1329). Each connection holder (infrastructure) implements it, and the connection management UI uses it |
| `diff_target.rs`      | Choosing the targets of "Compare with diff tool" (#1382). Pure functions that do not depend on UI types |
| `exclude_patterns.rs` | Patterns excluded from copy / move (`*.tmp;node_modules/`, #1406)       |
| `file_type_group.rs`  | Single definition of the extension groups (executable / archive / image / video / audio / document) |
| `finish_action.rs`    | Action on job completion (#1460). The type of a reservation that runs exactly once when all file operation jobs in the process have finished |
| `google_export.rs`    | The table of formats used when writing native formats such as Google Docs out to byte sequences that can be taken out (#1874 / #1885) |
| `item_metadata.rs`    | Model of item metadata (EXIF capture date and time, image size, audio tags, page count of documents, #1385). Reading is done by `item_metadata` in infrastructure |
| `jump_list.rs`        | The item model of the taskbar Jump List (#799) and the public abstraction |
| `live_search.rs`      | Following the search result list (#2250). `LiveSearchFileSystem`, which re-matches the changes delivered by `watch_subtree` and turns them into differences |
| `mouse_gesture.rs`    | Pure logic of mouse gestures (#1436). Converts movement while the right button is held into a direction sequence and matches it |
| `overlay_state.rs`    | The meaning of the "state" overlaid on one item (#479)                  |
| `path_patterns.rs`    | Matching wildcard patterns that point at locations (`\\server\*`, `Z:\*`) (exclusions from auto refresh #1375 and from automatic preview loading #1471) |
| `rename_assist.rs`    | Aids for the single-item rename dialog (#2676). Name formatting, and cutting out the part of the current name |
| `romaji.rs`           | Converting romaji to hiragana readings (migemo-enabled incremental search, #864) |
| `split_size.rs`       | Size specification of file splitting and the naming convention of parts (#868) |
| `suspicious_name.rs`  | Detecting file names built to deceive (names whose extension looks different from the real one) (#1372) |
| `sync_status.rs`      | Sync state of one item in cloud storage (#1105)                         |
| `timestamp_shift.rs`  | Relative shifting of timestamps (#1465). A specification that shifts by a fixed amount from the original time |
| `timestamp_tolerance.rs` | Tolerance for modification times (#1485). The form in which "how large a difference counts as the same time" is resolved from the settings |
| `update_check.rs`     | Pure logic of the update check (#803). Version comparison of release tags and the abstraction of the source |
| `user_command.rs`     | Argument templates of user-defined external commands (launcher) (#867)  |
| `visibility_filter.rs` | Rules of visibility during enumeration (hidden attribute #835 + always-hidden patterns #1457). Placed in domain because recursive enumeration uses the same rules |
| `zone_identifier.rs`  | The meaning given to the URL security zone of the Mark of the Web (`Zone.Identifier`) (#1373) |
| `error.rs`            | The unified error type `AppError` and the mapping to i18n message keys |

#### Capability traits (capability-based design)

`FileSystem` holds only the **minimal read contract**; every other ability is split out into an individual trait.
A file system implements only the capabilities it supports, and overrides the accessors on the `FileSystem` side to return itself.
Every accessor defaults to `None`, and **the caller treats `None` as "this capability is absent" and
either falls back or rejects the operation** (merged into `WritableFileSystem` in #695; watching made a capability in #693).

| Capability                | Accessor                | File systems that implement it          | Handling when `None`                      |
| ------------------------- | ----------------------- | --------------------------------------- | ----------------------------------------- |
| `WritableFileSystem`      | `as_writable()`         | Local / `GraphFileSystem` / `RestCloudFileSystem` / WebDAV / S3 / Seafile / MEGA / `ConnectionFileSystem` (SFTP, FTP) / archive FS (only ZIP among physical archives. #1477) | Read-only (nested archives, archives other than ZIP, pseudo-root file systems) |
| `CompressibleFileSystem`  | `as_compressible()`     | Local only                              | The entry guard of the compress/extract commands rejects it |
| `ShellActionFileSystem`   | `as_shell_actionable()` | Local / shell namespace                 | Falls back to `as_web_openable()`         |
| `WebOpenableFileSystem`   | `as_web_openable()`     | `GraphFileSystem` / `RestCloudFileSystem` / WebDAV / Seafile (#857 / #858) | No way to open externally                 |
| `ExportableFileSystem`    | `as_exportable()`       | `RestCloudFileSystem` (only the native formats of Google Drive are actually converted. #1874. The format to write can be chosen in settings #1885) | Every item is carried as it is through `open_read` |
| `WatchableFileSystem`     | `as_watchable()`        | Local only                              | No watching (manual refresh only)         |
| `SearchableFileSystem`    | `as_searchable()`       | `GraphFileSystem` / `RestCloudFileSystem` / shell namespace (#1301. File systems that have a server-side search API) | The search backend falls back to a recursive walk beneath it |
| `LiveSearchFileSystem`    | `as_live_search()`      | `SearchFileSystem` (#2250. Only for results gathered by a walk—a recursive walk or an external index—whose base FS has `as_watchable()`, whose condition is not empty, and which is not an empty-folder search (`empty:folders`)) | Search results do not follow changes (falls back to manual refresh) |

`SearchFileSystem` (`search://`) does not hold these itself, and delegates `as_writable()` / `as_shell_actionable()` /
`as_web_openable()` / `as_exportable()` as they are to the file system that the search came from (because the item paths of search results are
the full locations of the actual items—an absolute path for local, a URL or a flat ID for cloud.
#1715). Only `as_compressible()` explicitly returns `None` (because the default destination path of compression would
become the search URL, which has no entity). `as_live_search()`, conversely, answers by its own decision (as in the table above, only a search
that meets the conditions returns itself).

`TagAggregateFileSystem` (`tag://{id}`, #1318) follows the same delegation convention in each method of `FileSystem`
(a synthetic response if the given path is its own location; otherwise delegation to **that path's own FS**),
but **returns `None` from every capability accessor**. An accessor takes no path argument,
so in a list whose items come from different file systems there is no way to decide "whose capability this is" (returning the FS of the first item
would silently make the second and later items be handled by another FS's implementation). An operation that needs per-item resolution is done by the caller
—copy / move goes through the `is_cross_fs_listing` route (#1644), opening / external opening through
`FileExecuteController::open_target`, and deletion awaits a cross-FS deletion container (#1757); for now the
ordinary guards reject them as read-only.

Besides the write operations (create, rename, delete, copy/move), `WritableFileSystem` also has judgment methods that
express the differences between file systems (`requires_create_before_write()` / `supports_native_transfer()` /
`needs_source_closed_before_write()` / `resolve_existing()`, and so on). The difference between ID-based clouds and path-based file systems is absorbed by these methods with default values, rather than by `matches!` on the
caller's side.

---

### Application layer (`src/application/`)

**The application service layer that implements the use cases. It depends on the Domain layer.**

| Module                         | Responsibility                                                                                                                       |
| ------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------ |
| `navigator.rs`                 | Navigation logic for moving between directories and to parent and child folders. The structure of `navigator/` is described later |
| `job_manager.rs`               | `JobManager`, which materializes file operations as `FileJob`s (a job per operation), hands out a `JobId`, and runs and tracks them. It runs on a background thread separate from the UI thread, which avoids freezing the UI. Details: [`architecture/file_operation_jobs.md`](architecture/file_operation_jobs.md) |
| `history_manager.rs`           | Holds the input history (address bar, dialogs), the exclusion-pattern history, the last folder per drive and the cursor memory, and **persists** them (`[history]`). The back / forward stack is not here: it is held per tab by `navigator/navigation_history.rs` and is not kept across a restart (#3059) |
| `auth_service.rs` / `auth_services.rs` | The use case of the OAuth authentication flow and token acquisition/refresh, and the store mapping a service kind to its `AuthService` |
| `item_model.rs` / `tree_item_model.rs` | Item models for the list/tree views (the data models supplied to the UI views)                                       |
| `roles_updater.rs`             | Updates the resolution of roles (icons etc.) in the visible range                                                                     |
| `batch_rename.rs`              | The headless core of batch rename (applying rules, composite rules that apply stages at once, computing old and new names, detecting collisions, building the reverse operations for batch Undo; #934 / #1386) |
| `folder_compare.rs` / `folder_sync.rs` | Folder comparison between the two panes (#861), and the computation of differences for recursive sync that uses it (#940) |
| `preview.rs`                   | The abstraction layer of the preview rendering foundation (Win32-independent types and pure logic, #795)                              |
| `web_open.rs`                  | Dispatching whether a file in the cloud opens in desktop Office or in the browser (#857 / #858 / #1063) |
| `unique_name.rs`               | Resolving unique names of generated items (numbering such as `New File (2)`, #541 / #774 / #1079)                                     |
| `item_condition.rs` | Matches the search token grammar by splitting it into "a name part (`NameMatcher`) + a metadata part (`SearchMatcher`)" (shared by the instant filter #1356, tag auto-assignment rules #1455, bulk pattern marking, and the `when` of user commands. `content:` / `empty:` / `tag:` are dropped and reported. Metadata conditions are kept by `parse_for_listing`; list-type callers evaluate them with the values already gathered by the walk (#2572 / #2578), while conditional operations and retention scopes have the job read them one item at a time (#2577)) |
| `mark_pattern.rs`              | The input format of pattern marks (`G`) (#1487). It parses the switches (`-D` / `-F` / `-U` / `-!` / `--`) and delegates the pattern body to `NameMatcher` (including the `m/…/` regular expression, #1444) |
| `location_alias.rs`            | Pure rules (`expand` / `alias_form_name` / `is_valid_alias`) that turn the folder aliases (`/name` `/$label` `~`, #1461) of the address bar, the move-destination dialog and the destination dialog (#2706) into the expanded location string. The list of bookmarks, known folders and volume enumeration are received through the `AliasSources` trait, so it does not depend on infrastructure (the presentation `location_alias_sources.rs` plugs in the real ones). Details: [`specs/ui/address_bar.md`](specs/ui/address_bar.md) §12 |
| `registered_folder_manager.rs` | Managing bookmarks. Details: [`specs/operations/registered_folders.md`](specs/operations/registered_folders.md) |
| `pinned_folder_manager.rs`     | Managing the list of pins in the "Pinned" section of the left pane (#657. Independent of bookmarks)                                   |
| `smb_connection_service.rs`    | Use case of SMB connections                                                                                                           |
| `removable_drives.rs`          | State of removable drives (#1495). A pure state holding "removable letter → device node to eject" and "letters being ejected", with no I/O (the `EjectController` background thread writes the judgment). **The only process-wide `static` in this layer**—a device is common to all windows, and the exclusion during ejection has to take effect in the watching of every window (`WatchState::allows`) |
| `bulk_create.rs`               | Building names for bulk file creation (#2678) (prefix + zero-padded number + suffix + extension) and the pre-creation check |
| `checksum_file.rs` / `file_hash.rs` | Formatting and parsing checksum files (`.sha256` / `.sha1` / `.md5` / `.sfv`) (#1391. Pure functions with no I/O), and computing file content hashes and matching them to expected values (#643) |
| `file_signature.rs`            | Types for the result of verifying a digital signature (Authenticode) and the request entry (#1240). Implemented in `infrastructure::authenticode` |
| `copy_verify.rs`               | Verification after a copy (#1387). Gathers and matches the `(source, landing)` of the files the job actually wrote in the transfer |
| `duplicate_finder.rs`          | Staged comparison for finding duplicate files (#879). Narrows down in the order size → first block → whole file |
| `file_split.rs`                | Splitting and joining files (#868). It deals only with `open_read` / `open_write`, so it works from any FS. Names are compared by the rule of the folder (`name_equivalence_in`; in an ordinary local folder Windows decides through `path_identity::ordinal_key`, #3395). For file systems that cannot write until the read is closed (WPD), it reads the source fully with `source_spool.rs` before writing (#2800) |
| `source_spool.rs`              | Reads the source fully into a temporary file (#2796). Shared by transfers within the same terminal (`job_manager`) and by splitting and joining (`file_split.rs`) |
| `file_type_summary.rs`         | File type summary (#1467). Counts the items of the list by extension |
| `folder_size.rs` / `folder_size_cache.rs` | On-demand computation of folder sizes (#39) and its persistent cache (#1415. Persistence is done by `folder_size_cache_repository` in infrastructure) |
| `text_convert.rs`              | Detecting and bulk-converting the character encoding and line endings of text files (#1369). Pure functions; the job does the reading and writing |
| `image_rotate.rs`              | The types for rotating the image file itself (#2016) (`QuarterTurn` / `RotateMode` / `RotateResult`) and the request entry `ImageRotator`; a pure function that reads the MCU from the JPEG SOF to decide whether it can be rotated losslessly; and the rule that reverses the rotation direction for a mirrored EXIF orientation. Implemented in `infrastructure::image_rotate` (injected by presentation, the same shape as `file_signature`) |
| `list_export.rs`               | Building and formatting the rows of the CSV/TSV export of the list (#1366) |
| `operation_log.rs`             | The pure types of the persistent operation log (#1449) (`SubjectItem` / `OperationSubjects` / `OperationLogEntry` / `LogOrigin` / `LogOutcome`). A job declares its targets with `FileJob::log_subjects`, and the completion notification carries them. Details: [`architecture/job_queue_visibility.md`](architecture/job_queue_visibility.md) |
| `transfer_rate.rs`             | Estimating the transfer rate and remaining time of file operations (#904) |
| `tag_manager.rs` / `tag_follow.rs` / `tag_rule.rs` | Holding file tags in memory and answering queries (the implementation of `TagStore`, #641 / #1317), making tags follow file operations (#1319), and the automatic tag assignment rules (#1455) |
| `tab_decoration_manager.rs`    | Holding tab decorations (color, name) in memory (#1437). Held per path; an entry with both unset is not kept |
| `connection_manager_service.rs` | The connection management use case that bundles the saved connections of connection file systems (SFTP / FTP / WebDAV / S3, etc.) as a `ConnectionRegistry` (#1329) |
| `archive_encoding.rs` / `archive_password.rs` | Per-archive reading specifications—the character encoding of file names (#1502) and the key of an encrypted archive (#1397) |
| `subtree_mask.rs`              | Mask matching on the job side (retention scope #2229, conditional copy / move #1451, conditional delete #2240, narrowing of folder sizes). It evaluates metadata conditions too (#2577) |
| `visibility_filter.rs`         | The entry that applies the visibility filter during enumeration (hidden attribute #835 + always-hidden patterns #1457). The rules themselves are in the domain `visibility_filter` |
| `watch_tuning.rs` / `icon_tuning.rs` / `preview_exclusion.rs` | Resolve the raw values of the settings into the form that the consumer handles—the debounce, thresholds and exclusions of watching (#1375), the responsiveness of icon retrieval (#1374), and the exclusion patterns of automatic preview loading (#1471) |
| `launch_rules.rs` / `viewer_rules.rs` | The table of "which file name is opened with which prefix" (#1384 / #1358 / #1919), and the resolution of the per-extension dispatch of `V` (view) (#1384) |
| `incremental_matcher.rs` / `migemo.rs` | The matching rules of incremental search (#864 / #1469), and the dictionary and query expansion of migemo (Japanese search by romaji) (#864. The dictionary file is not bundled) |
| `name_sort.rs`                 | Natural-order sort rules for file names (#1357). Compares serial numbers as numbers |
| `nav_sync.rs`                  | Pure logic of the continuous path sync mode (#1432). When one side moves, it decides where the opposite side goes |
| `rename_tokens.rs`             | Tokens inserted into the name template and replacement string of batch rename (`{taken}` / `{width}` etc. #2573 / #1370, `{name}` / `{counter}` etc. #1386) |
| `remote_edit.rs`               | Deciding on edit sessions of remote files (#1458). Fetches into a temporary folder, edits with an external editor, and writes back on every save |
| `smart_paste.rs`               | The I/O-free part of smart paste (#1367). When the clipboard has no files but has text or an image, building the file name of the `.txt` / `.png` created by pasting, turning text into bytes, and interpreting `CF_DIB` and converting it to PNG |
| `update_check_service.rs`      | Deciding when to run the update check (rate limiting), and judging whether the fetched latest release is newer (#803) |
| `home_model.rs` / `jump_list.rs` | Building the cards laid out on the Home screen (`home://`, #681), and building the two categories shown in the Jump List (#799) |
| `overlay_provider.rs`          | The provider of item state overlays (#479). An abstraction that supplies the state of one directory that file system enumeration cannot obtain |

#### navigator/ submodules

The route that resolves a `FileSystem` from a scheme (a variant of `VirtualPath`) is organized as a **registry with registration**
(#691). `FileSystemRouter`'s `resolve()` used to handle every variant in one huge `match`, but it was replaced with the "`Vec<Arc<dyn _>>` + `supports()` first-match
dispatch" already proven with `ArchiveProvider`, so adding a scheme is completed by "one provider + a registry entry".

| Module                   | Responsibility                                                                           |
| ------------------------ | ---------------------------------------------------------------------------------------- |
| `filesystem_router.rs`   | `FileSystemRouter`. The entry of FS resolution for a path. The resolution itself is delegated to the `SchemeProvider` registry. It has `resolve()`, which accompanies a current location, and `resolve_initial()` for the time of creation when it is not anywhere yet (without the latter, the reuse condition of an archive's FS is wrongly satisfied, #1199) |
| `scheme_provider.rs`     | The `SchemeProvider` trait, the implementation for each scheme, and `build_scheme_providers()` (described later) |
| `scheme_registry.rs`     | The integrated scheme registry (#777). It gathers the section pseudo roots and the cloud service descriptors `SchemeDescriptor` into a **single table**, and demotes `SectionSpec` / `CloudServiceSpec` to projection views of it |
| `path_resolver.rs`       | Resolving and normalizing path strings                                                    |
| `cloud_file_systems.rs`  | The slot store of created cloud file systems (`CloudFileSystems`). The dependencies needed to create pseudo-root file systems (bookmarks, Pinned, the settings store) are also injected at startup, and the router refers to them from here |
| `ancestry.rs`            | Builds the sequence "topmost ancestor → … → itself" from a `VirtualPath` (#676). The tree's automatic expansion and the breadcrumbs use the same sequence |
| `navigation_history.rs`  | The back/forward stack of navigation, held per tab and not persisted (#3059). Input history is the job of `history_manager.rs` |
| `sharing_url_resolver.rs`| Resolves the sharing link URLs of SharePoint / OneDrive / Dropbox to canonical URLs through the FS (anything that is not a sharing link passes through. The decision is the single domain function `is_opaque_sharing_location()`) |
| `item_location.rs`       | Turns one item of a list into a canonical URL usable for storing and matching (#657 / #1317). It also holds the decision `is_cross_fs_listing`, which tells whether a synthetic list whose items come from different file systems per item (`pinned://` / `sync://` / `tag://{id}`) |

The vector that `build_scheme_providers()` builds is evaluated by **first match**. The implementation is the following 17 kinds
(as of 2026-10, 20 instances enter the resolver's list—the cloud being 6 instances of the generic implementation—and
`Search` and `TagQuery` are stacked behind them for 22 in total), and **the registration order is the priority order as it is**.
Among those that accept `Physical`, `LocalSchemeProvider` is always placed last, so that the stoppers for pseudo roots (`Physical` containing `://`, such as `onedrive-root://`) and for unsupported schemes
are not pre-empted by it.

| Order | Provider                    | Paths it handles                                         |
| -- | ----------------------------- | -------------------------------------------------------- |
| 1  | `OneDriveRootSchemeProvider`  | `onedrive-root://` (a synthetic view that bundles Personal / Business) |
| 2  | `SharePointRootSchemeProvider`| `sharepoint-root://` / `sharepoint-site://{url}`          |
| 3  | `SectionSchemeProvider`       | Section pseudo roots (`home://` / `drives://` / `cloud://` / `pinned://` / `sync://` / `wsl://` / `devices://` / `tag://`) |
| 4  | `ServerSharesSchemeProvider`  | Server-only UNC (`\\HOST`). Supplies the share list (#1489) |
| 5  | `ArchiveSchemeProvider`       | `VirtualPath::Archive` (selects an `ArchiveProvider` by extension) |
| 6  | `ShellSchemeProvider`         | `VirtualPath::Shell` (the shell namespace)                |
| 7  | `SftpSchemeProvider`          | `VirtualPath::Sftp` (`sftp://`)                           |
| 8  | `FtpSchemeProvider`           | `VirtualPath::Ftp` (`ftp://` / `ftps://`)                 |
| 9  | `WebDavSchemeProvider`        | `VirtualPath::WebDav` (`webdav://` / `davs://`)           |
| 10 | `S3SchemeProvider`            | `VirtualPath::S3` (`s3://` = HTTPS / `s3http://`, #407)   |
| 11 | `SeafileSchemeProvider`       | `VirtualPath::Seafile` (`seafile://` = HTTPS / `seafilehttp://`, #2537) |
| 12 | `MegaSchemeProvider`          | `VirtualPath::Mega` (`mega://`, #2536. The whole authority is the sign-in name) |
| 13 | `WpdSchemeProvider`           | `VirtualPath::Wpd` (`wpd://<device name>/…`, #1401). `WpdDevices::resolve` looks up the connected device by name |
| 14 | `CloudSchemeProvider` × 7     | Each cloud service. **7 instances of the generic implementation** for SharePoint / Google Drive / Dropbox / Box / pCloud / OneDrive Personal / OneDrive Business (the two OneDrive ones tell the same `OneDrive` variant apart by URL) |
| 15 | `UnsupportedSchemeProvider`   | Stops a `scheme://` that none of the above pre-empted (an unsupported scheme) with a dedicated error before it falls to the local FS (#1302). **Always immediately before `LocalSchemeProvider`** |
| 16 | `LocalSchemeProvider`         | Any `VirtualPath::Physical` (**always last among those that accept `Physical`**) |
| —  | `SearchSchemeProvider`         | `VirtualPath::Search` (`search://`). Stacked behind `Local`, and **not in the resolver's list (`LocationFileSystemResolver`)** |
| —  | `TagQuerySchemeProvider`       | `VirtualPath::TagQuery` (`tag://{id}`). Same as above |

Search and tag aggregation use the list of the 15 rows above (20 instances) to resolve the start and the items of a synthetic view.
If these two themselves were put in the list, a synthetic view would hand the resolution back to itself, so they are stacked separately behind `Local`.
`Search` / `TagQuery` do not accept `Physical`, so they do not interfere with the catch-all convention.

### Asynchronous file operation architecture

File operations run in the following flow so as not to block the UI thread (the main thread).

1.  **Request**: user action -> `CommandHandler` -> submit a job to `JobManager`. A `JobId` is assigned, and the job is sorted by the
    **lane** that `FileJob::lane()` returns (#445)
    - `Exclusive` (default): the dispatcher works through the `crossbeam_channel` queue and **by default runs one at a time,
      serially**. If parallelism is chosen in the settings, only jobs whose resource keys do not intersect run side by side (#1475).
      File operations in general (copy/move/delete/create/rename/compress/extract/sync, etc.)
    - `Concurrent`: each job is **run in parallel** with `thread::spawn`. Read-type work (listing, tree expansion,
      role resolution, sorting, preview generation, shortcut resolution) and walks that
      should not block other file operations (bulk application of view settings, the walk of folder sync)
2.  **Worker Thread**: In either lane, COM is initialized as an STA (`COINIT_APARTMENTTHREADED`) at the start of the thread
    (`ComScope`), and `FileJob::execute()` is run
3.  **Execution**: the actual operation is delegated to the capabilities of the resolved `FileSystem` (`as_writable()` etc.).
    It is the **local file system implementation** that uses `IFileOperation` (a Win32 API); for clouds and
    remote file systems, it becomes calls to each protocol's API and streaming transfer
4.  **Notification**: completion and progress are wrapped into the variants of `AppMessage`, and the single custom message
    `WM_APP_DISPATCH` is sent to the main window with `PostMessageW` (asynchronous) (#685)
5.  **Update UI**: the main window receives the message and updates the UI (reloading the list, etc.)

For the details of the lanes, the list of `FileJob`s, and the condition for showing the progress dialog (decided by `op_type`, not by the lane), see
[`architecture/file_operation_jobs.md`](architecture/file_operation_jobs.md); the delivery convention of `AppMessage` is in
[`architecture/async_message_flow.md`](architecture/async_message_flow.md).

---

### Infrastructure layer (`src/infrastructure/`)

**Handles the connection to external systems (file systems, configuration files, etc.). It implements the traits of the Domain layer.**

| Module                                      | Responsibility                                               |
| ------------------------------------------- | ------------------------------------------------------------ |
| `local_filesystem.rs`                       | The Windows local file system implementation of the `FileSystem` trait |
| `archive_filesystem.rs`                     | The archive file system implementation of the `FileSystem` trait (only ZIP among physical archives is writable; everything else is read-only) |
| `zip_edit.rs`                               | The edit synthesizer for ZIP archives (#1477). Copies existing entries into a new archive as their original byte ranges, and synthesizes only the additions, deletions and renames. The write side of `ArchiveFileSystem` (`archive_filesystem/writable.rs`) uses it through `ArchiveEditor`: [`development/archive_providers.md`](development/archive_providers.md#writing-1477) (#1477) |
| `zip_provider.rs` and the other `*_provider.rs` | `ArchiveProvider` implementations. They support ZIP / RAR / 7z / the tar family / gz / bz2 / xz / zst / lz4 / CAB / ISO / LZH. Holding the providers and selecting one by extension is done by `ArchiveSchemeProvider` (#691). Details: [`development/archive_providers.md`](development/archive_providers.md) |
| `rest_cloud_filesystem.rs` / `graph_filesystem.rs` / `cloud_primitives.rs` | The common foundation of cloud file systems (#689). Clouds are divided into **2 clusters**: the four simple REST services (Dropbox / Box / Google Drive / pCloud) are based on `RestCloudFileSystem<P>` + `CloudProvider`, and the Graph twins (OneDrive / SharePoint) on `GraphFileSystem<P>` + `GraphProvider`. All the two share is the primitives of `cloud_primitives` (streaming download, response validation, progress display names) |
| `sharepoint_filesystem.rs` / `onedrive_filesystem.rs` / `google_drive_filesystem.rs` / `dropbox_filesystem.rs` / `box_filesystem.rs` / `pcloud_filesystem.rs` | The service-specific points plugged into the foundations above (URL structure, models, authentication, error formatting). Implementation guide: [`development/cloud_storage_providers.md`](development/cloud_storage_providers.md) / individual specifications: [SharePoint](specs/filesystem/sharepoint.md) / [OneDrive](specs/filesystem/onedrive.md) / [Google Drive](specs/filesystem/google_drive.md) / [Dropbox](specs/filesystem/dropbox.md) / [Box](specs/filesystem/box.md) / [pCloud](specs/filesystem/pcloud.md) |
| `connection_filesystem.rs` (`connection_filesystem/`) | The common foundation of connection (non-HTTP) protocol file systems (`ConnectionFileSystem<P>` + `ConnectionPool<P>`). It gathers the sessions, connection pool and reconnection of SFTP/FTP. Choosing a foundation for a new FS and the minimum requirements: [`development/filesystem_requirements.md`](development/filesystem_requirements.md) |
| `sftp_filesystem.rs` / `ftp_filesystem.rs`  | The protocol implementations of SFTP (#539) / FTP and FTPS (#871) plugged into the foundation above |
| `s3_filesystem.rs` (`s3_filesystem/`)       | Amazon S3 / S3-compatible storage (`s3://` is HTTPS, `s3http://` is plain HTTP, #407). It is an HTTP implementation that signs each request with SigV4, and fits neither the connection foundation nor the REST foundation, so, like WebDAV, it **implements `FileSystem` directly** |
| `seafile_filesystem.rs` (`seafile_filesystem/`) | The Seafile Web API (`seafile://` is HTTPS, `seafilehttp://` is plain HTTP, #2537). It fits neither the OAuth-based REST foundation nor the non-HTTP connection foundation, so it **implements `FileSystem` directly**. The boundary path is `/<repo_id>/<path inside the library>` |
| `wpd_filesystem.rs` (`wpd_filesystem/`)     | WPD (Windows Portable Devices) = MTP/PTP devices (`wpd://<device name>/<storage>/…`, #1401). It puts USB phones and cameras on ③ `ConnectionFileSystem<WpdProvider>` (one provider = one device, no credentials or saved connections). `com` (a thin layer over WPD COM) / `object_tree` (resolving a path to an object ID, and its cache) / `provider` / `transfer` / `devices` (enumeration, naming, `WpdDevices`). Details: [`specs/filesystem/wpd.md`](specs/filesystem/wpd.md) |
| `webdav_filesystem.rs` (`webdav_filesystem/`) | WebDAV (`webdav://` / `davs://`, #870). It speaks HTTP, so it does not fit the connection foundation, and its structure differs from the REST foundation, so it **implements `FileSystem` directly** |
| `smb_filesystem.rs`                         | **Connection lifecycle management** for SMB (network shares) (`SmbConnectionManager`). File operations on UNC paths themselves are handled by `LocalFileSystem`, so this is not itself a `FileSystem` implementation |
| `server_share_filesystem.rs`                | A read-only pseudo file system that supplies the share list of a server-only UNC (`\\HOST`) with `WNetOpenEnumW` (#1489). Beneath a share, `LocalFileSystem` handles it. Details: [`specs/filesystem/smb.md`](specs/filesystem/smb.md) §9 |
| `shell_filesystem.rs`                       | The `FileSystem` implementation of the shell namespace (Recycle Bin, etc.) ([Shell Namespace](specs/filesystem/shell.md)) |
| `search_filesystem.rs`                      | A pseudo file system that supplies search results (`search://`) (#482 / #650) |
| `tag_aggregate_filesystem.rs`               | A read-only pseudo file system that supplies the cross-cutting aggregation of tags (`tag://{id}`), and the supply of the children of the "Tags" heading (`tag://`) (#1318). Items that have been tagged can be anywhere, so it resolves the source FS **per item** (`LocationFileSystemResolver`). Details: [`specs/ui/tags.md`](specs/ui/tags.md) |
| `section_root_filesystem.rs` / `drives_root_filesystem.rs` / `cloud_root_filesystem.rs` / `pinned_root_filesystem.rs` / `synced_folders_filesystem.rs` / `wsl_root_filesystem.rs` / `devices_root_filesystem.rs` / `home_root_filesystem.rs` | Read-only pseudo file systems that supply the contents when a section heading of the tree (`drives://` / `cloud://` / `pinned://` / `sync://` / `wsl://` / `devices://` / `tag://`) is opened in the ListView (#656 / #657 / #658 / #1318 / #1508 / #2467 / #2468 / #2470 / #2761). The children of `sync://` are the folders of desktop sync clients, found from SyncRootManager and five client-specific sources ([`specs/filesystem/synced_folders.md`](specs/filesystem/synced_folders.md)). The common implementation is gathered in `SectionRootFileSystem`, and each file is responsible only for supplying its child items. The children of `devices://` (#1401) are the connected WPD devices (their destination is `wpd://<name>/`), and like WSL, the heading exists only while a device is connected: it is built at startup when a device is enumerated, and inserted or removed as the first device is plugged in or the last one unplugged (#3323). `home://` (#681) is also mounted in the same form but **has no children**—its contents are drawn by the card view, not by enumeration ([`specs/ui/home_view.md`](specs/ui/home_view.md)) |
| `recent_files.rs`                           | "Recent files" on the Home screen (#681). Resolves the `.lnk` files of the shell's Recent folder (`FOLDERID_Recent`) in newest-first order |
| `onedrive_root_filesystem.rs` / `sharepoint_root_filesystem.rs` | Pseudo file systems that supply the synthetic views of the OneDrive top (`onedrive-root://`, #608) and the SharePoint top / sites (`sharepoint-root://` / `sharepoint-site://`, #609) |
| `auth.rs` (`auth/`)                         | DPAPI token storage (`dpapi_token_storage`), OAuth token provision (`oauth_token_provider`), and the page returned to the browser on the callback (`oauth_callback_page`). Details: [`specs/auth/overview.md`](specs/auth/overview.md) |
| `credential.rs` (`credential/`) / `dpapi_crypto.rs` | Persistence of credentials and connection profiles (DPAPI / JSON) and the DPAPI encryption primitives |
| `cert_tofu.rs`                              | TOFU verification of TLS server certificates and persistence of trusted certificates (FTPS / `davs://`) |
| `chunk_uploader.rs` / `upload_config.rs`    | Chunked upload for clouds. Details: [`specs/operations/chunk_upload.md`](specs/operations/chunk_upload.md) |
| `directory_watcher.rs`                      | Watching external changes of local folders. The watch handle implements `DirectoryWatch`, and `LocalFileSystem` implements `WatchableFileSystem`, which exposes the capability. Details: [`architecture/directory_watcher.md`](architecture/directory_watcher.md) |
| `volume_labels.rs`                          | The file system name of one local drive for the drive bar tooltip (`local_file_system_name`, #3378; a network drive has none, because the name is only what the server claims, and a `subst` drive has that of the real drive), and enumerating the volume labels of local drives (#1461, `/$label`). The enumeration queries only fixed disks, removable drives, CD-ROMs and RAM disks under `SEM_FAILCRITICALERRORS`, and leaves out network drives (getting the label stalls the UI thread for tens of seconds) and `subst` (which duplicates the label of the real drive). Details: [`specs/ui/address_bar.md`](specs/ui/address_bar.md) §12.2 |
| `dos_device.rs`                             | Assigning drive letters (#1414, the equivalent of `subst`). A thin wrapper over `DefineDosDeviceW` / `QueryDosDeviceW`, holding the check for a free letter, assigning, removing, and interpreting the real target of `subst`. Definitions for the same letter pile up, so a free letter is checked again right before assigning, and when removing, only the current definition is removed by exact match. It returns immediately (no I/O), so it may be called from the UI thread |
| `network_drive.rs`                          | Network drives (the OS's network connections, #1378). The OS-standard assignment dialog (`WNetConnectionDialog1W`), disconnecting (`WNetCancelConnection2W`; `CONNECT_UPDATE_PROFILE` also erases a persistent assignment), and querying the target of a drive letter (`WNetGetConnectionW`. The UNC conversion in `local_filesystem::resource_key` uses it too). It does not touch the saved connections inside the app (`smb_filesystem` / #1329) |
| `http_client.rs` / `graph_api_utils.rs`     | The HTTP client and Microsoft Graph API utilities            |
| `async_utils.rs`                            | Bridges the asynchronous HTTP of cloud file systems to the synchronous `FileSystem` contract (`block_on_async`) |
| `fs_boundary.rs` / `transfer_utils.rs` / `temp_spill.rs` | Assertion of the path convention at FS boundaries (#963), common handling of cross-FS transfers, and handling that writes the contents of a virtual FS item to a temporary file (#849 / #1062) |
| `preview_resolver.rs` / `thumbnail.rs` / `system_icon.rs` | Preview resolution (WIC / `IPreviewHandler`, #795 / #849), thumbnail generation (`IShellItemImageFactory`, #534), and icon index resolution |
| `google_drive_icons.rs` | The icons of Google-native Drive files on a PC without Google Drive for desktop: one 256 px PNG per kind from Drive's icon host, a disk copy under `cache\gdrive-icons\`, and a shared cache that `IconRef`'s remote band points at (#3067) |
| `shortcut.rs` / `internet_shortcut.rs` / `shell_new.rs` / `external_open.rs` | Resolving the targets of `.lnk` / `.url`, enumerating and generating "New" templates (#884), and opening a URI in an external app / the default browser (#857) |
| `terminal_launch.rs`                        | Launching a terminal with the current folder as the working directory. It falls back in the order Windows Terminal → `pwsh` → `powershell` (#877). When something other than Windows Terminal has been **explicitly chosen** as the OS "Default terminal application", it skips the first candidate and leaves the choice of host to the OS console handoff (#1503) |
| `registry.rs` / `com_scope.rs`              | The shared wrapper for reading the Windows registry (#1071) and the RAII guard for COM apartment initialization |
| `dll_search.rs`                             | Restricts the process-wide default DLL search to System32 (`SetDefaultDllDirectories`, #3216), called first in `main` so that a DLL planted next to the exe is not loaded by bare name. The static imports are covered by `build.rs`: `/DEPENDENTLOADFLAG:0x800`, and `/DELAYLOAD` for the imports whose dependency tree leaves the KnownDLLs |
| `zip_utils.rs`                              | Utilities shared by the browsing side of ZIP (`ZipArchiveProvider`) and the extracting side (`local_filesystem::archive`). Typing key-related errors (#1397), password candidates, decoding and normalizing entry names, and converting MS-DOS date and time |
| `single_instance.rs` (`single_instance/`)   | Single instance and named-pipe IPC (#487)                    |
| `config_repository.rs` / `config_migration.rs` / `smb_connection_repository.rs` | Persistence of settings and SMB connection information. Versioning and migration of the settings schema: [`development/config_migration.md`](development/config_migration.md) |
| `tab_set_repository.rs`                     | Persistence of tab sets (#1396) (`tab_sets.toml`). It holds no cache and reads on every operation |
| `json_file.rs`                              | Shared reading and writing of the plain JSON stores (`known_hosts.json`, `*_trusted_certs.json`, `connections/*.json`) (#2875). Only a missing file counts as empty. An unparsable original is copied to `<name>.invalid` (`.invalid.1`, … when an earlier, different copy is there) before it can be overwritten: when the cached TOFU stores load it, or right before each write of a profile file. A write is refused when the file cannot be read or the copy fails, and every write goes through a temporary file and a rename |
| `fingerprint_store.rs`                      | The store shared by the SFTP `known_hosts.json` and the FTPS / WebDAV trusted certificates (#2876). A record reaches memory only after the file write succeeded, so a failed write leaves nothing trusted that the file does not have. A trust that could not be saved goes into a separate session-only slot (`trust_for_session`) that is never written to the file and is looked up first |
| `device_eject.rs`                           | Resolves drive letter → the disk's device node → a removable node (the disk itself or up to its direct parent), and requests a safe removal with `CM_Request_Device_EjectW` (#1495). It classifies the kind of veto (`PNP_VETO_TYPE`) into a reason for the user. All of it is I/O that can block, and is for background threads only |
| `folder_size_cache_repository.rs`           | Reading and writing the persistent folder size cache (#1415) (`folder_sizes.toml`). It can be rebuilt, so a broken original is not set aside and it starts empty |
| `settings_archive.rs`                       | Exporting / importing the whole settings (`config.toml` / `tags.toml` / `tab_sets.toml`) (#1504). The zip + manifest form, validation, and atomic replacement: [`specs/operations/configuration.md`](specs/operations/configuration.md) |
| `operation_log_repository.rs`               | The persistent operation log (#1449). It appends one entry per line to `operation_log.jsonl` next to the exe, written by a dedicated thread (`OperationLogWriter`). When the count exceeds the retention count, it is rewritten with the newer side |
| `unresolved_filesystem.rs`                  | The filler FS for a location that is not resolved yet (#1802). A `FileSystem` that yields nothing, used to express a tab being in the "state of holding nothing" |
| `everything_search.rs` (`everything_search/`) | Uses voidtools Everything as the external index of `search://` (#651). Faster than the default recursive walk; divided into IPC, conversion of the search syntax, and the coverage judgment |
| `item_metadata.rs` / `sync_status.rs`       | Resolution backends that query the OS property system—item metadata (EXIF, audio tags, page count, #1385) and cloud sync state (`System.StorageProviderState`, #1105) |
| `overlay.rs` (`overlay/`)                   | Concrete implementations of the providers of item state overlays (#479) (`overlay/git_status.rs` and others) |
| `app_paths.rs` / `tag_repository.rs`        | Where the app's data files (`config.toml` / `tags.toml` / `tab_sets.toml` / `folder_sizes.toml`) live (#1317), and the persistence of tags (`tags.toml`) |
| `archive_wiring.rs` / `code_page.rs` / `dos_time.rs` | Wiring around archives—the wiring that hands per-archive values (encoding #1502, key #1397) to the provider (#1972), decoding names by Windows code page (#1502 / #1633), and converting MS-DOS date and time |
| `path_identity.rs` / `win32_path.rs` / `user_sid.rs` | Identity check of paths that does not touch the file system, how to build UTF-16 paths to hand to Win32 (#1198 / #1327), and getting the user SID and the session of the current process |
| `network_path.rs` / `network_reachability.rs` / `known_network_hosts.rs` | I/O-free check of whether a path goes over the network (#1374), the reachability probe of network shares (#1376), and the known SMB servers added to the "Network" folder (#2561) |
| `link_info.rs`                              | `NativeLinkInfoReader`, the implementation of `domain::link::LinkInfoReader`: the target of a symbolic link or a junction, whether it exists, the other names of a hard link and the named streams (`FindFirstStreamW`), for the details pane (#3373 / #3374). Creating links is in `local_filesystem/link.rs` |
| `known_folder_names.rs`                     | The table from the real path of a known folder (Downloads, Documents, etc.) to its localized display name (#2320) |
| `process_launch.rs` / `external_app_launch.rs` / `explorer_launch.rs` / `user_command_launch.rs` | The common part of launching external processes (a direct `CreateProcessW` call), and the launches that ride on it—registered external apps (viewer #855, editor #1490), Explorer (#1360), and user-defined external commands (#867) |
| `process_exit_wait.rs`                      | Waits on another thread for a launched external process to exit and notifies (to close a remote edit session, #1458) |
| `diff_tool.rs` / `diff_temp.rs`             | Detecting and launching the external diff tool (WinMerge is the default candidate) (#1382), and the temporary storage for remote files fetched to hand to it |
| `elevation_trust.rs` / `authenticode.rs` / `zone_identifier.rs` | The DACL check of whether a path may be launched as administrator (#1360), verifying Authenticode signatures (`WinVerifyTrust`, #1240), and reading, writing and deleting `Zone.Identifier` (Mark of the Web) (#1373; writing marks the copies fetched for opening, #2896, and the files extracted or copied in from an archive or a remote, #3213) |
| `restart_manager.rs` / `power.rs` / `startup_registration.rs` | Querying the processes that hold a file (Restart Manager, #1348), power operations (sleep / hibernate / shutdown, #1460), and automatic start at sign-in (`Run` under HKCU, #1441) |
| `explorer_verb.rs` | "Open with NextFiler" in the Explorer context menu (the shell verb under HKCU, #1398) |
| `keyboard_layout.rs` / `wic_image.rs`       | Determining the installed keyboard layout (once at first launch, #1529), and the shared image decoding through WIC (full-size preview #795, thumbnails of images in archives #1445) |
| `image_rotate.rs` / `replace_file.rs`       | Rotating the image file itself (#2016. JPEG is rotated as DCT coefficients with `BitmapTransform`, and dimensions that cannot be rotated losslessly are returned untouched. PNG/BMP use `IWICBitmapFlipRotator`. EXIF is carried over, the embedded thumbnail is removed, and the pixel dimensions are swapped), and the common handling that atomically replaces an existing file with the contents of a temporary file via `ReplaceFileW` (on failure it restores from the backup name. Shared with `zip_edit`) |
| `jump_list.rs`                              | Registering the taskbar Jump List (#799, `ICustomDestinationList`). The application `jump_list` decides what goes in it |
| `github_release_source.rs` / `migemo_dict_loader.rs` | The `ReleaseSource` implementation that fetches the latest release from GitHub Releases (#803), and loading the migemo dictionary file that the user placed (#864) |
| `filetime_utils.rs`                         | Utilities for formatting and converting file times           |
| `i18n.rs`                                   | Initialization and management of internationalization (multi-language support) |

#### local_filesystem submodules (`src/infrastructure/local_filesystem/`)

The implementation of `LocalFileSystem` is split into submodules by responsibility. Which Windows API
each operation goes through, and how it handles the Recycle Bin, elevation and partial failure, is in
[Local File System Operations](specs/filesystem/local.md).

| Module          | Responsibility                               |
| --------------- | -------------------------------------------- |
| `query.rs`               | Listing directories and reading file information |
| `crud.rs`                | Creating, renaming and deleting files/folders |
| `link.rs`                | Link creation (hard link / symbolic link / junction. A junction hand-builds `REPARSE_DATA_BUFFER` and uses `FSCTL_SET_REPARSE_POINT`. #1342) |
| `transfer.rs`            | Copy and move operations of files (`IFileOperation`) |
| `archive.rs`             | Archive-related operations (the implementation of `CompressibleFileSystem`) |
| `archive_source.rs`      | `ArchiveSource`, the reader of archive files (#2074). It reopens and resumes after a transient network error on a NAS, and records the origin of a failure in `SourceFailure`. Shared by the browsing-side `*_provider.rs` (for rar, the crate opens the entry walk from the path, so only the disconnect detection rides on it) and `archive.rs`. That nothing goes back to a bare `File::open` is bound by `tests/archive_source_open_scan_test.rs` (#2122): [`development/archive_providers.md`](development/archive_providers.md#reading-archive-files-archivesource) |
| `shell_action.rs`        | Executing shell actions (the implementation of `ShellActionFileSystem`. Open / edit / properties / restoring from the Recycle Bin / permanent delete) |
| `progress_sink.rs`       | Capturing progress and the actual destination through `IFileOperationProgressSink` |
| `validation.rs`          | File name validation (reserved name check, etc.) |
| `win32_error_codes.rs`   | Helpers that judge Win32 failure codes. The HRESULT constants that indicate cancellation of a shell operation, and `win32_code()`, which extracts the Win32 code from a `windows::core::Error` (`Error::code()` returns an HRESULT, so comparing it directly with a raw code kills the whole branch. #1673). It is also called from outside the local FS—`terminal_launch.rs` |
| `acl.rs`                 | Adjusting the access rights (DACL) after a transfer (#1583). The local implementation of `WritableFileSystem::adjust_transfer_acl` |
| `ntfs_attributes.rs`     | Changing NTFS-specific attributes (compression `C` / encryption `E`) (#1464) |
| `resource_key.rs`        | Resolving resource keys for parallel execution (#1475). A Volume key maps a `subst` drive to its real target (details: [`architecture/job_queue_visibility.md`](architecture/job_queue_visibility.md)) |
| `write_denied.rs`        | Maps an access denial at the place being written to the dedicated `AppError::WriteAccessDenied` (#2343) |
| `total_bytes.rs`         | Computing the total byte count of a local transfer (#1234). The denominator of progress that `IFileOperation` does not give |
| `unbuffered_read.rs`     | Reading that bypasses the OS file cache (for verification after a copy, #1387) |
| `sparse.rs`              | Keeping a sparse file sparse through a local copy / move / duplicate (#3377). Notes the source's allocated ranges before the shell carries an item and punches the gaps back into the destination after it |
| `extract_output.rs`      | Writing out to the extraction destination (#2081) |
| `fat_limit.rs`           | Refusing a file over 4 GiB - 1 byte before the first byte is written when the destination is FAT / FAT32 (#3375). Called by `open_write`, by the extraction of an entry, and through `WritableFileSystem::check_fits` by the streaming transfer before it reads the source |
| `elevation_probe.rs`     | A live check that measures the behavior of each route when a non-elevated process writes to a place only administrators can write (#1450. `#[ignore]`, not run in CI) |
| `tests.rs`               | Unit tests of LocalFileSystem                |

---

### Presentation layer (`src/presentation/`)

**The UI layer that uses the Win32 API. It receives user operations and calls the Application layer.**

#### windows/
| Module                       | Responsibility                                           |
| ---------------------------- | -------------------------------------------------------- |
| `main_window.rs`             | Creating one main window and its window procedure         |
| `shared_services.rs`         | Per-process shared services. All windows hold the same `Arc` (#798) |
| `window_registry.rs`         | The registry of open windows. The destination of IPC, posting settings changes to all windows, deciding to exit at the last window (#798), and the save order at session end (#2194) |
| `ui_thread.rs`               | OLE/GDI+ initialization and the message loop. It belongs to the thread, so it is separated from the window (#798) |
| `main_window_initializer.rs` | Initializing the window and components                   |
| `main_window_layout.rs`      | Layout computation when the window is resized            |
| `main_window_actions.rs`     | Executing actions such as file operations and navigation |
| `window_state.rs`            | Window state management (focus, selection, theme, etc.)  |
| `listview_notify_handler.rs` | Handling notifications from the ListView                 |
| `treeview_notify_handler.rs` | Handling notifications from the TreeView                 |
| `pane_layout.rs`             | Pane layout computation (`single` / `dual`)              |
| `file_operation_notifier.rs` | Progress/completion notifications of file operations     |
| `job_ui_delegate.rs`         | The UI-side implementation of the `JobUi` trait (reflecting jobs in the UI) |
| `attention.rs`               | Drawing attention when a job completes or input is awaited (#2669). Following the settings, it flashes the taskbar when the window is not in front, and restores the window to its original size if minimized (both off by default) |
| `finish_action.rs`           | Reserving the action on job completion, and the process-wide ledger of "in progress" (#1460). Closing a window does not stop jobs |
| `home_view_notify_handler.rs` | Handles `WM_NOTIFY` from the Home view (#681)           |
| `resident.rs` (`resident/`)  | Resident operation (#1441). The hidden host window, the tray icon and `RegisterHotKey` (`host.rs`), and the model of the tray right-click menu (`tray_menu.rs`) |

##### main_window/ submodules
| Module            | Responsibility                               |
| ----------------- | -------------------------------------------- |
| `app_message.rs`  | The `AppMessage` type and the delivery convention of the single custom message `WM_APP_DISPATCH` (#685) |
| `app_messages.rs` | Handling of received `AppMessage`s           |
| `input.rs`        | Handling mouse and keyboard input events     |
| `layout.rs`       | Window layout handling                       |
| `lifecycle.rs`    | Managing the initialization and shutdown lifecycle of the window |
| `menu_bar.rs`     | Drawing the menu bar in the dark theme (#3504) |
| `placement.rs`    | Bringing the window position back from off-screen (#1419) |

##### window_state/ submodules

`WindowState` is divided into `*_state.rs`, which holds the state itself, and `*_controller.rs`, which operates on it
(`pane_controller.rs` was split into controllers by concern in #889).

| Module                           | Responsibility                       |
| -------------------------------- | ------------------------------------ |
| `state.rs`                       | Definition of the core state (the `WindowState` struct) |
| `initialization.rs`              | Initialization of the window state   |
| `pane_manager.rs` / `pane_controller.rs` / `pane_lifecycle_controller.rs` | Management, control, and creation/destruction of the panes (the left and right panels) |
| `tab.rs`                         | Tab state management                 |
| `closed_tabs.rs`                 | Record of closed tabs (#1343, within the session, up to 20 entries) |
| `tab_list.rs`                    | Ordering and filtering of the tab list popup (#1392), and re-resolving from identity |
| `goto_list.rs`                   | Building, deduplicating and filtering the candidate list of Go to Location (#1425) (gathering the candidate sources and committing are in `omnibar_controller.rs`) |
| `tab_set_controller.rs`          | Capturing (`capture`) and applying (replace / append) tab sets (#1396), and the save and delete dialogs |
| `tab_set_menu.rs`                | The popup of saved tab sets (open / append / delete) |
| `layout_state.rs` / `layout_controller.rs` | Layout state management and control |
| `theme_state.rs`                 | Theme state management               |
| `ui_components.rs`               | Managing references to UI components |
| `navigation_controller.rs`       | Control of navigation (moving, history, restoring the selection) |
| `directory_listing_controller.rs`| Submitting directory enumeration and reflecting the results |
| `dir_watcher_controller.rs`      | Re-establishing folder watching and reflecting change notifications (via `as_watchable()` of #693) |
| `drive_mount_controller.rs`      | Mounting a folder to a drive letter and unmounting it (#1414, the equivalent of `subst`). At each merge point of mounting (the free-letter popup of the command, the submenu of the list right-click) and unmounting (the command, the drive bar, the tree), it reports the result with a toast and re-syncs the drive display of all windows |
| `eject_controller.rs`            | Safe removal of drives (#1495). At the merge point of the entry points (the command, the drive bar, the tree), it removes the watching of all windows, then requests the removal in the background and reports the result with a toast. The judgment of whether removal is possible is also run in the background |
| `network_drive_controller.rs`   | Assigning and disconnecting network drives (#1378). Assignment opens the OS-standard dialog by modal posting; disconnecting (the command, the drive bar, the tree) merges into one point, removes the watching of all windows with the same mark as ejection, disconnects in the background, and on success resets the tabs that were open to the UNC side |
| `roles_controller.rs`            | Control of resolving roles (icons, thumbnails, etc.) in the visible range |
| `search_controller.rs` / `search_state.rs` | Incremental search control and state |
| `omnibar_controller.rs`          | Mediating the modes of the Omnibar (the unified input field) (#644) |
| `tree_controller.rs` / `tree_view_state.rs` | Tree view control and state |
| `file_operation_controller.rs`   | Control of file operations (split under `file_operation_controller/` into context / folder_registration / operations / pin / copy_dir_tree (copying the folder structure #1365) / dedicated_panic (releasing the wait when a job on the dedicated route panics #2646) / filtered_delete (conditional delete #2240)) |
| `file_operation_logic.rs`        | Internal logic of file operations    |
| `file_execute_controller.rs`     | Control of executing (opening) files |
| `file_ops_properties.rs`         | Managing the state of properties operations |
| `undo_controller.rs`             | The Undo/Redo command stack (#541). Arbitrary-selection Undo (#1463), which undoes only a step in the middle of the history, is in `undo_controller/selective.rs`. Details: [`architecture/undo_redo.md`](architecture/undo_redo.md) |
| `folder_compare_controller.rs` / `folder_sync_controller.rs` | The command bodies of folder comparison marks (#861) and folder sync (#940) |
| `preview_controller.rs`          | Control of the preview pane (#795)   |
| `archive_encoding_controller.rs` / `archive_password_controller.rs` | Per-archive reading specifications—the character encoding of file names (#1502) and explicit key input (#2177). The former applies to the physical archive at the root, the latter to the identity of the innermost archive |
| `view_settings_controller.rs`    | Applying and persisting view settings (`ViewProperties`) |
| `status_ui_controller.rs`        | Updating the display of the status bar and similar |
| `folder_bar_controller.rs`       | Syncing the list of the folder bar (#1431) (checking the generation of bookmarks) and handling requests from the bar (navigation, context menu, the "»" list) |
| `applied_view_settings.rs`       | View settings already reflected in this window's list and tree (natural-order sort, always-autofit, #2384). With one flag per process and the difference from this per-window value, it decides whether each window that received the settings OK reflects them into its own tabs |
| `bulk_create_controller.rs` / `checksum_controller.rs` / `text_convert_controller.rs` / `list_export_controller.rs` | The command bodies of bulk file creation (#2678), creating checksum files and bulk verification (#1391), bulk conversion of character encoding / line endings (#1369), and CSV/TSV export of the list (#1366) |
| `image_rotate_controller.rs` | The command body of rotating the image file itself (#2016). Confirming the targets and the location, submitting a job that rotates only losslessly (the history covers only what could be rotated, via `ForwardBulkChange`), and the confirmation of the count and of re-encoding on completion |
| `file_verify_controller.rs` / `duplicate_finder_controller.rs` / `folder_size_controller.rs` | The command bodies and result reflection of file verification (#643 / #1240), duplicate file search (#879), and on-demand folder size computation (#39) |
| `diff_controller.rs` / `remote_edit_controller.rs` | The command bodies of Compare with diff tool (#1382) and editing remote files (#1458, the non-local branch of `E`) |
| `user_command_controller.rs`     | Launching user-defined external commands (launcher) (#867, `Ctrl+U`) |
| `tag_controller.rs`              | Assigning/removing file tags, and launching the tag definition management dialog (#641 / #1317) |
| `transfer_report_controller.rs`  | Shows the items a transfer did not carry together on completion, and resubmits the ones chosen (#1904) |
| `command_sequence_controller.rs` / `key_prefix_controller.rs` | Sequential execution of a sequence of built-in commands (#1536), and the state between receiving the first stroke of a two-stroke binding (`"X K" = "command"`) and waiting for the second (#1351) |
| `cascade_dest_menu.rs`           | The cascading destination menu (#1359). Walks down the bookmarks in hierarchical popups and copies / moves to the chosen folder |
| `popup_host.rs`                  | The only merge point that opens popup menus (#1725) |
| `sort_menu.rs` / `group_menu.rs` / `filter_preset_menu.rs` / `saved_filter_menu.rs` / `mark_preset_menu.rs` / `open_with_menu.rs` / `history_popup.rs` | Various popups—sort (#1480), the criterion of group display (#2570), presets of the instant filter (#1356), saved filters (#1451), presets of pattern marks (#1487), the "open with" apps when several are assigned to the same name (#1919), and navigation history (#1389) |
| `dialog_path_completion.rs` / `omnibar_path_completion.rs` | The main-window side of subfolder completion for the move-destination and destination dialogs (#2317) and the `Edit` mode of the Omnibar (#1377) |
| `home_controller.rs`             | Switching the display of the Home screen (`home://`, #681) and loading its contents |
| `overlay_controller.rs`          | Starting the walk of item state overlays (#479) and taking in its results |
| `locale_controller.rs`           | The controller that gathers into one place the display surfaces rebuilt on a locale switch (#334 / #1667 / #1675) |
| `migemo_state.rs`                | Holding the migemo dictionary and its loading state (#864) |
| `watch_state.rs` / `global_hide_state.rs` | One place each that decides how automatic refresh (directory watching) takes effect (#1375. Drives being ejected are excluded too) and how the always-hidden patterns common to all folders take effect (#1457) |
| `fs_event_stat.rs` / `fs_invalidation_controller.rs` / `folder_existence.rs` | Moving the per-item stat needed to apply differences of watch events to a background thread (#1206), sweeping out tabs holding an invalidated FS (#1593), and the progress state of the existence check of the displayed folder (#552 / #1198) |
| `jump_list_controller.rs` / `startup_tabs.rs` | Updating the taskbar Jump List (#799), and deciding the location each pane opens first at startup (#1472) |
| `preview_advance_controller.rs` / `slideshow_controller.rs` | Advancing the preview to the next/previous file (#1408), and the preview slideshow (automatic advance at a fixed interval, #2015) |
| `metadata_sort_controller.rs`     | The full walk for sorting by a metadata column (#1385) |
| `mark_copy_controller.rs` / `mark_memory.rs` | Transcribing marks to the opposite pane (#1459), and restoring the mark state from before the last file operation (#1394) |
| `disk_space.rs` / `op_label.rs`   | The acquisition state of the free disk space on the status bar (#680 / #1192), and the operation label of job submission (#2018) |

#### components/
| Module                  | Responsibility                                             |
| ----------------------- | ---------------------------------------------------------- |
| `specs.rs`              | View operation traits such as `ListViewOperation` / `TreeViewOperation`, and DPI-aware size constants |
| `view_factory.rs`       | Creation factory of views (list/tree)                      |
| `address_bar.rs`        | Address input bar (the single COMBOBOX that is the substance of the Omnibar) |
| `omnibar.rs`            | Mode definitions of the Omnibar (the unified input field). Switches among path input / filter / search and so on in one input field (#644) |
| `breadcrumb_bar.rs`     | The breadcrumb bar. Placed overlapping the same rectangle as the address bar (#676. Split into event_handler/renderer/state under `breadcrumb_bar/`) |
| `drive_bar.rs`          | The drive selection bar (owner-draw. Split into event_handler/layout/renderer/state under `drive_bar/`) |
| `folder_bar.rs`         | The folder bar (the permanent bookmark bar, #1431. Owner-draw. Split into event_handler/renderer/state/accessible under `folder_bar/`). Details: [`specs/ui/folder_bar.md`](specs/ui/folder_bar.md) |
| `toolbar.rs`            | The command bar (#677. Split into commands/event_handler/renderer/state under `toolbar/`). Details: [`specs/ui/toolbar.md`](specs/ui/toolbar.md) |
| `menu.rs` / `menu_builder.rs` | The menu bar                                         |
| `status_bar.rs`         | The status bar                                             |
| `cloud_status_icons.rs` | Cloud connection state icons                               |
| `date_time_field.rs`    | The date and time input field. Owner-draw, following the dark theme (split into model/renderer/state under `date_time_field/`) |
| `pane.rs`               | Pane management                                            |
| `preview_host.rs`       | The preview rendering host (renders the resolved preview content to a child window, #795). The COM calls of `IPreviewHandler` are made by `preview_host/handler_session.rs` on a dedicated STA thread per display, and are abandoned if there is no response (#1363). Details: [specs/ui/preview_pane.md](specs/ui/preview_pane.md) |
| `tab_control.rs`        | The tab control (split into event_handler/renderer/state under `tab_control/`) |
| `info_tip.rs`           | The info tip shown when hovering an item (#896)            |
| `tooltip.rs`            | Per-rectangle tooltips (a thin wrapper of `TOOLTIPS_CLASS`) |
| `toast_notification.rs` | Toast notifications                                        |
| `home_view.rs`          | The card view of the Home screen (`home://`) (split into event_handler/layout/renderer/state under `home_view/`). Details: [`specs/ui/home_view.md`](specs/ui/home_view.md) |
| `popup_menu.rs`         | Owner-draw popup menu in the Windows 11 style (#853 / #678) |
| `path_completion.rs` / `path_completion_session.rs` | The pure rules of subfolder completion in path input (#1377), and the completion state machine for EDIT-based input fields (the move-destination and destination dialogs) (#2317) |
| `scheme_completion.rs`  | The rules of the remote scheme candidates shown when path editing is blank or a scheme name is half typed (#1493). The candidates are drawn from `domain::virtual_path::REMOTE_SCHEMES` |
| `job_list.rs` / `job_history.rs` | Building the rows of the job list (#2019), and the in-session history of completed jobs (#2020) |
| `notification_history.rs` / `undo_history.rs` | The history of toast notifications (#1411), and the row model of the undo history list (#1463) |
| `operation_log.rs` | Building one entry of the persistent operation log (#1449) (`entry_from` / `origin_of`, and `shell_op_entry` for the shell-run Recycle Bin operations, #3030), and the rows, search and export body of the list |
| `split_drop_overlay.rs` | A translucent marker showing the extent where the new pane will appear while a tab is carried to the right edge of the list (#1497) |

> The substance of the file list and the folder tree is not Win32's native ListView/TreeView, but
> `itemviews/` (`ItemListView`), implemented uniformly as owner-draw.
> One view implementation covers both the list and tree modes, and it is operated through the
> `ListViewOperation` / `TreeViewOperation` traits of `specs.rs`.

#### itemviews/
| Module                  | Responsibility                                             |
| ----------------------- | ---------------------------------------------------------- |
| `item_list_view.rs`     | `ItemListView` itself. Owner-draw rendering of both list and tree modes (split under `item_list_view/` into renderer / input / dnd / inline_edit / node_ops / placeholder / ports / selection_ops / view_ops, and also accessible (MSAA #802) / uia (UI Automation #1223) / auto_hide (automatic hiding of columns by width #1422) / autofit (column width autofit #1499) / gesture (mouse gestures #1436) / group_focus (focus on group headings #1292) / label_layout / rubber_band (rectangle selection #838) / scroll_markers and search_highlight (display of incremental search matches #2294)) |
| `columns.rs`            | The column registry (the `ColumnDef` table). The extension foundation for column kinds and row drawing attributes. Details: [`development/columns_and_roles.md`](development/columns_and_roles.md) |
| `controller.rs`         | Input events and state control                             |
| `layouter.rs`           | Row and column layout computation (`layouter/grid_groups.rs` is the vertical geometry when group headings are inserted into the grid display #1291) |
| `selection_manager.rs`  | Multiple selection and management of the selection state   |
| `thumbnail_cache.rs`    | The LRU cache of view-side thumbnails (#534)               |
| `clipboard.rs`          | Copy/cut to and paste from the clipboard (#872-874. Split into file_group / path_text under `clipboard/`) |
| `drag_source.rs` / `external_drop_target.rs` | Dragging from NextFiler to the outside / another pane (#589 / #590), and drops arriving through OLE (#588. The receiving surfaces are two kinds: the item view and the tab bar #1730) |
| `virtual_data_object.rs`| Delayed-rendering drag from cloud/archive file systems to external apps (#597. Gathering the sequence of entries is done by `virtual_data_object/collect.rs` on a background thread, #1521; the zone for the Mark of the Web by `virtual_data_object/zone.rs`, #3259, and for the files after the first, offered to Explorer only, by `mark_streams.rs` / `receiver.rs`, #3260) |
| `shell_binding.rs`      | Shared helper that obtains shell-made COM objects (`IDataObject` / `IContextMenu`) from the selected local paths |
| `shell_context_menu.rs` | Integration of the shell context menu (#797)               |
| `file_colors.rs`        | Coloring by extension, dim display of hidden files (#865), and the warning color of deceptive names (#1372) |
| `overlay_badges.rs` / `tag_badges.rs` | Resolving the colors of item state overlays (#479) and file tags (#641 / #1317) and reflecting them in rows |

#### panels/
| Module                  | Responsibility                                             |
| ----------------------- | ---------------------------------------------------------- |
| `address_bar_panel.rs`  | The sidebar Panel that contains the address bar            |
| `tree_view_panel.rs`    | The sidebar Panel that contains the tree view              |

#### dialogs/
| Module                                                | Responsibility                                     |
| ----------------------------------------------------- | -------------------------------------------------- |
| `dialog_helper.rs` / `control_builder.rs` / `dialog_theme.rs` / `handler.rs` / `service.rs` / `layout_constants.rs` / `modal_parent.rs` | The common dialog foundation (centering, creating controls, applying the theme, shared handling, and disabling the parent that a nested modal holds down) |
| `file_operation_dialog.rs`                            | The path input dialog for copy/move/delete         |
| `file_progress_dialog.rs`                             | The progress dialog of file operations             |
| `delete_confirm_dialog.rs` / `overwrite_confirm_dialog.rs` | Confirmation dialogs for delete/overwrite     |
| `batch_rename_dialog.rs`                              | The batch rename dialog (#935)                     |
| `folder_compare_dialog.rs` / `sync_preview_dialog.rs` | Specifying the conditions of folder comparison (#861) and previewing sync differences (#940) |
| `property_dialog.rs`                                  | The dialog that displays file properties. Details: [`specs/ui/dialogs/properties.md`](specs/ui/dialogs/properties.md) |
| `timestamp_dialog.rs`                                 | The dialog for changing timestamps. Details: [`specs/ui/dialogs/properties.md`](specs/ui/dialogs/properties.md) |
| `settings_dialog.rs` (`settings_dialog/`)             | The settings dialog. The categories are canonically defined by `CATEGORIES` in `settings_dialog/category.rs`, and each panel is `settings_dialog/category/panel_*.rs` (the main ones: Appearance / View / Viewer / Font / Language / Theme / Bookmarks / Network / Google Drive / Box / Key bindings / File operations / Verification / Auto Update). For how to add a category, see the top of `category.rs` |
| `auth_dialog.rs`                                      | The OAuth authentication dialog                    |
| `cloud_connections_dialog.rs` / `cloud_connection_edit_dialog.rs` | List and editing of the cloud bookmarks ([spec](specs/ui/dialogs/cloud_connections.md)) |
| `sharepoint_site_dialog.rs`                           | The SharePoint site input dialog                   |
| `smb_connect_dialog.rs` / `smb_connections_dialog.rs` | SMB connection input and list dialogs              |
| `sftp_connect_dialog.rs` / `ftp_connect_dialog.rs` / `webdav_connect_dialog.rs` | Connection input dialogs of SFTP / FTP / WebDAV |
| `registered_folder_dialog.rs`                         | The dialog for editing bookmarks                   |
| `s3_connect_dialog.rs` / `seafile_connect_dialog.rs` / `mega_connect_dialog.rs` | Connection input dialogs of S3 (#407) / Seafile (#2537) / MEGA (#2536) |
| `connections_dialog.rs` / `connect_flow.rs`          | The dialog that manages the saved connections of connection file systems (#1329), and the connection establishing flow (common to SFTP / FTP / WebDAV / S3 / Seafile / MEGA) |
| `archive_password_dialog.rs`                          | The password input dialog for encrypted archives (#1397) |
| `bulk_create_dialog.rs` / `text_convert_dialog.rs`    | Dialogs for bulk file creation (#2678) and bulk conversion of character encoding / line endings (#1369) |
| `checksum_create_dialog.rs` / `checksum_verify_dialog.rs` / `file_verify_dialog.rs` | The creation options and verification results of checksum files (#1391), and the results of file verification (#643 / #1240) |
| `duplicate_options_dialog.rs` / `duplicate_dialog.rs` | The pre-walk options of duplicate file search (#1466) and its results (#879) |
| `exclude_pattern_dialog.rs` / `export_list_dialog.rs` / `file_type_summary_dialog.rs` | Input of the exclusion patterns for copy / move with exclusions (#1406), the options of the CSV/TSV export of the list (#1366), and the file type summary (#1467) |
| `finish_action_countdown_dialog.rs`                   | The countdown of the action on job completion (#1460) |
| `job_list_dialog.rs` / `notification_history_dialog.rs` / `undo_history_dialog.rs` / `transfer_report_dialog.rs` | The job list (#2019), notification history (#1411), undo history (#1463), and the list of items a transfer did not carry (#1904) |
| `operation_log_dialog.rs` | The operation log screen (#1449). A modal with search, details and export. Its entries are the Tools menu and the command `operation-log` |
| `keybinding_edit_dialog.rs` / `launch_rule_edit_dialog.rs` / `user_command_edit_dialog.rs` | Adding and editing one entry, opened from a settings panel—key bindings (#1409), launch dispatch (#1384 / #1358), and user-defined external commands (#867) |
| `tag_manage_dialog.rs` / `tag_rules_dialog.rs`        | Managing tags (create, rename, change color, delete) and editing the automatic tag assignment rules (#641 / #1317 / #1455) |
| `about_dialog.rs` / `shortcut_help_dialog.rs`         | About (#1183) and the list of keyboard shortcuts (cheat sheet, #906, `F1`) |
| `path_completion_popup.rs` / `settings_transfer.rs`   | The candidate list of subfolder completion shown directly under the input field (#2317), and the operation flow of exporting / importing the whole settings (#1504) |

#### keyboard/

The canonical source of the key bindings is the `BINDINGS` table in `binding.rs` (#878). For the correspondence between keys and operations, see
[`specs/operations/keyboard.md`](specs/operations/keyboard.md).

| Module           | Responsibility                             |
| ---------------- | ------------------------------------------ |
| `binding.rs`     | The default key binding table `BINDINGS` (#878). `binding/parse.rs` interprets the chord strings of the settings, and `binding/merge.rs` layers `[keybindings]` on top to build the effective binding table (#41). `binding/keymap_draft.rs` is a Win32-independent model holding the editing state of the key bindings editing panel (#1409) |
| `handler.rs`     | The key event handler (entry point)        |
| `handlers/`      | Handlers per focus target (global / list_view / tree_view / address_bar / command_input / filter_input / preview) |
| `key_mapping.rs` | Mapping from key codes to constant names   |
| `constants.rs`   | Key code constants                         |
| `navigation.rs`  | Navigation key handling                    |
| `search.rs`      | Incremental search                         |
| `tab_ops.rs`     | Tab operation key handling                 |
| `cheat_sheet.rs` | The content model of the list of shortcuts (cheat sheet) (#906). Pure data generation that does not touch Win32, building "category → rows" from three sources including the effective binding table |
| `global_hotkey.rs` | Interpreting and validating the chord of the global hotkey (#1441), and converting to and from the two Win32 representations (the set it accepts is decided with the same parser and reservation predicate as `[keybindings]`, and it requires `Ctrl` or `Alt` to be included) |

#### command_handler/ submodules
| Module          | Responsibility               |
| --------------- | ---------------------------- |
| `navigation.rs`        | Navigation command handling |
| `file_ops.rs`          | File operation command handling |
| `view.rs`              | View command handling       |
| `control.rs`           | Application control command handling |
| `network.rs`           | Network/cloud connection command handling |
| `auth_orchestrator.rs` | Orchestrating the OAuth authentication flow |
| `tests.rs`             | Tests of the command handler |

#### Others
| Module                | Responsibility               |
| --------------------- | ---------------------------- |
| `command_handler.rs`    | The command handler itself   |
| `command_registry.rs`   | The single registry of commands (#876). The menu bar and the command bar refer to the same definition |
| `location_alias_sources.rs` | `AppAliasSources`, the supplier for folder alias expansion (#1461). It passes bookmarks (a copy for one commit), known folders (`FOLDERID_Profile` etc.; existence is not checked), and volume enumeration (`infrastructure::volume_labels`) in the form of `application::location_alias::AliasSources`. Shared by Enter in the address bar, the move-destination dialog, the destination dialog (#2706), and resolving the parent in path completion |
| `breadcrumb.rs`         | Breaks a `VirtualPath` down into a sequence of clickable hierarchy segments (#676). It also generates the chevron flyout items (child folders) (#825) |
| `key_event_filter.rs`   | Filtering of key events      |
| `keyboard_handler.rs`   | Integration of keyboard handlers |
| `accessibility.rs`      | Common handling that exposes control names to assistive technology (screen readers) (#802). `accessibility/bar.rs` is the common provider that exposes the items of owner-draw bars (#1222) |
| `motion.rs`             | Fluent motion (#682). Connects state changes such as hover with a short fade. `motion/window_fade.rs` is the wiring for owner-draw controls that repaint the whole window |
| `command_registry/`     | Beneath `command_registry.rs`. `user_entries.rs` is the alias layer of user-defined commands (#1344) |
| `theme.rs`              | Theme management (colors). Split into the Fluent color tokens in `theme/color_tokens.rs` and the Windows 11 type ramp in `theme/typography.rs`. Details: [`specs/ui/theme.md`](specs/ui/theme.md) |
| `dark_mode.rs`          | Detecting and applying dark mode. Details: [`specs/ui/theme.md`](specs/ui/theme.md) |
| `icon_helper.rs`        | Getting file icons and the app icon (#2193) |
| `image_loader.rs`       | Loading and drawing SVGs / images |
| `glyph_icon.rs`         | Renders Segoe Fluent Icons glyphs and custom icons (SVG, #2607) to an `HICON` |
| `gdiplus.rs`            | Antialiased rounded-corner drawing with GDI+ (#675) |
| `glass_buffer.rs`       | The 32bpp DIB back buffer for drawing child windows on the Mica extended frame (#822) |
| `paint.rs`              | GDI helpers for translucent compositing (lays down with `AlphaBlend` the translucency that `FillRect` cannot paint. #838 / #1429) |
| `text_draw.rs`          | Common wrapper of `DrawTextW` (the workaround for the crash on an empty string, #1073) |
| `text_ellipsis.rs`      | Middle ellipsis that keeps the extension (built by hand because `DT_*` has none, #1470 / #1554) |
| `error_notification.rs` | Displaying error notifications |
| `utils.rs`              | Presentation layer utilities |
| `wheel.rs`              | Reads the Windows "lines to scroll" setting and turns the wheel rotation into a scroll distance (`notch_distance`, #3417), and carries the part of less than a pixel over to the next message (#3385) |
| `constants.rs`          | Constant definitions (layout, timers, etc.) |

---

## 4. Dependency Rules

```
┌─────────────────────────────────────────────────────────────┐
│                      Presentation                            │
│    (Win32 API, UI Components)                               │
├─────────────────────────────────────────────────────────────┤
│                      Application                             │
│    (use case implementation)                                  │
├─────────────────────────────────────────────────────────────┤
│                        Domain                                │
│    (pure Rust, no external dependencies)                       │
├─────────────────────────────────────────────────────────────┤
│                     Infrastructure                           │
│    (Win32 API, file system, configuration files)                 │
└─────────────────────────────────────────────────────────────┘

Dependency direction: top → bottom (an upper layer may depend on a lower layer)
Exception: the Infrastructure layer implements traits of the Domain layer, so it depends on the Domain layer
```

### Principles of dependency

1. **The Domain layer depends on no other layer** — it does not
   `use` Application / Infrastructure / Presentation, and does not touch the `windows` crate (the Win32 API) either. That does not mean it uses no external
   crates at all: it does use platform-independent ones, for serialization and error definitions
   (`serde` / `thiserror` / `chrono` / `regex` / `url` / `log`, etc. Test code also uses `toml` / `serde_json`)
2. **The Application layer, as a rule, works through the traits of the Domain layer** — it receives a concrete `FileSystem` implementation
   as `Arc<dyn FileSystem>` and does not know the implementing type
3. **The Infrastructure layer implements the traits of the Domain layer**
4. **The Presentation layer uses the Application layer and the Infrastructure layer in combination**

#### Exceptions to Principle 2 (Intended Dependencies)

Among the Application layer, **the places that are themselves responsible for creating and wiring file systems or for executing OS functions** need to know
concrete types, so they depend on the Infrastructure layer intentionally. Below are **all 18 modules**, test code excluded
(measured from the production code in `src/application/` that references `crate::infrastructure`).

| Dependent                                  | Dependency and reason                                               |
| ------------------------------------------ | ------------------------------------------------------------------- |
| `navigator/scheme_provider.rs` / `navigator/scheme_registry.rs` | Their job is to **construct** the `FileSystem` of each scheme, so they refer to the concrete FS types and to the path constants of the pseudo roots. In addition, `LocalSchemeProvider::is_archive_file` asks `network_reachability::unreachable_host` before looking a physical archive up (#3171). It runs on the UI thread (argv / IPC, the startup folder, the address bar): usually the verdict is already cached by the argv classification, and otherwise the UI waits at most the probe budget instead of about 21 seconds of `FindFirstFileW` |
| `navigator/filesystem_router.rs` / `navigator.rs` | They receive the connection holder types of SFTP/FTP/WebDAV/S3/Seafile/MEGA (`SftpConnections` etc.). In addition, `navigator.rs` uses the filler FS for the state where a tab holds nothing (`unresolved_filesystem::UnresolvedFileSystem`, #1802), and before enumerating it asks `network_reachability::unreachable_host` about the reachability of the network share (#1376. It involves DNS, TCP and MPR I/O, so `navigator.rs` calls it only from `list_for_request` on the worker; the archive check of `scheme_provider.rs` above is the one UI-thread caller. Tests pin the judgment by swapping a thread_local) |
| `navigator/ancestry.rs`                    | Fills a break in the ancestor chain with the path constants of the pseudo roots (`CLOUD_ROOT_PATH` etc.) |
| `navigator/item_location.rs`               | Decides whether a list is synthetic by the path constants of the pseudo roots (`PINNED_ROOT_PATH` / `synced_folders_filesystem::SYNCED_ROOT_PATH`) |
| `job_manager.rs`                           | COM initialization of the worker thread (`ComScope`)                 |
| `job_manager/jobs.rs`                      | The places where a job body calls OS functions directly (`shell_new::create_from_template` / `shortcut::create_shortcut`); the production reader that reads the values of metadata conditions (`item_metadata::MetadataResolver`. Handed to conditional operations, expanding descents, and narrowing by folder size, #2577 / #1984); the judgment that keeps the recursion of the Shell namespace from descending into items that do not point at a real folder (PC, Network, etc.) (`shell_filesystem::shell_location_is_filesystem`, #2298); the direct stat used to record folder sizes (`local_filesystem::query::direct_modified`. The mtime shown in the list does not follow changes in the contents on NTFS, #2327); the acquisition of the allocation used by the disk usage computation (`local_filesystem::query::file_allocation`. The AllocationSize of enumeration is wrong with WOF compression and hard links, #1481); and the mapping of access denial at the place where the list export writes a temporary file directly (`local_filesystem::write_denied::admin_required_or`, and `temp_file_denied_or` for creating the temporary file. It reports writes that cannot be elevated with dedicated wording, #2343 / #2725); whether a left item of a folder sync would land on a right item that is kept, and whether a rename changes only the case of a name (`path_identity::same_name`, #3391 / #3476); and which paths are still asked about after a cancellation, since they stay on local disks (`local_filesystem::query::stays_on_local_volumes`, #3467) |
| `job_manager/diff_fetch.rs`                | Writing the Mark of the Web on the copy fetched for opening (`zone_identifier::write`. An NTFS alternate data stream written with `CreateFileW`; the zone itself comes from the source through the Domain trait, `FileSystem::fetched_copy_zone`). #2896 |
| `job_manager/same_name.rs`                 | Whether two items of one transfer land on the same name in a local folder (`path_identity::ordinal_key`). A pair that is missed would be overwritten, so Windows decides, as for `folder_compare.rs`. #3404 |
| `file_split.rs`                            | Whether two part or output names are the same in a local folder (`path_identity::ordinal_key`). In an ordinary folder Windows decides, so names that only a Unicode lowercase form shares stay apart; a case-sensitive folder compares exactly, decided per folder by `name_equivalence_in`. #3395 |
| `job_manager/scheduler.rs`                 | Identity check of resource keys (`path_identity::same_wide`. A Win32 ordinal comparison that compares volume GUIDs and `\\server\share` case-insensitively). #1475 |
| `item_model.rs`                            | The placeholder index when an icon is unresolved (`system_icon::placeholder_icon_index`), and the identity check of rows (`path_identity`. In the differencing keyed by the path of search results, it treats rows from the Everything route and watch events that differ only in the case of the spelling as the same row, #2250) |
| `smb_connection_service.rs`                | Executing SMB connections (`SmbConnectionManager`) and persisting connection information |
| `archive_encoding.rs`                      | The default code page of ZIP entry names (`code_page::CP_UTF8`. One constant shared with the browsing and extracting sides), and the identity check of archives (`path_identity`. Windows' ordinal, case-insensitive comparison is a Win32 call). #1283 / #1502 |
| `folder_compare.rs`                        | Whether two names are the same in a local folder (`path_identity::same_name`). Windows keeps some names apart that share a Unicode lowercase form, so the decision is the Win32 ordinal comparison. Folder sync and folder comparison both go through this index. #3391 |
| `archive_password.rs`                      | Identity check of archives (`path_identity`). The key for looking up the key of an encrypted archive per archive has to follow the same rule as `archive_encoding.rs`, so they share the same comparator. The temporary path of a nested archive is read as its identity through `identity_for` (an alias, #1972)—`JobArchivePassword`, shared by the extract job and the copy/move job, is looked up with this too (#2187). #1397 |
| `subtree_mask.rs`                         | The judgment that, before the job-side mask matching reads metadata conditions, removes abnormal names that the shell cannot address (`win32_path::has_shell_unaddressable_component`. Handing a name such as one with a trailing period to the property store reads something else after normalization—the same rule as `metadata_matches` of the search FS). The reading of the values itself is by injecting a `RoleResolver`, and the production `MetadataResolver` is passed by the job (`jobs.rs`). #2577 |

The Application modules other than the above (`batch_rename` / `folder_sync` /
`unique_name` / `preview` / `web_open` / `roles_updater`, and so on) depend
only on Domain and touch neither Win32 nor concrete file systems, so they can be unit-tested
with `MockFileSystem` alone.

Note that `grep -rl "crate::infrastructure" src/application/` returns **49 files**.
Of these, 24 are test code (23 under `job_manager_test/` and `file_split/case_tests.rs`), and of the remaining 25 files, **7 files** (`preview.rs` /
`roles_updater.rs` / `home_model.rs` / `jump_list.rs` / `overlay_provider.rs` / `tag_manager.rs` /
`icon_tuning.rs`) are
**only doc-comment links** that point at default backend implementations and the like, and are not dependencies in code.
The real dependencies are exactly the 18 modules in the table above.

The "Dependent" column of the table is written as a path relative to `src/application/`. This list and the counts in the prose of this section are
checked against the actual references by `tests/architecture_dependency_doc_test.rs`, so if modules are added or removed and
the table is left unfixed, `cargo test` fails (#1544).

---

## 5. Main Data Flows

### Getting the file list

Enumeration runs as a job in the `Concurrent` lane, and the results are poured **in batches** into a `ListingSink`
(#533). `list_directory` does not return a `Vec<FileItem>`, and it can be canceled in the middle of the walk.

**There are two occasions on which the navigator state (`current_path` / `current_fs` / history) is committed, and they are mutually exclusive**
(#557). In the active visible tab, `StreamingSink` puts a `NavCommit` on the **first batch**,
and `handle_list_dir_partial` calls `begin_navigation()` to commit without waiting for enumeration to finish
(because "current directory"-based operations such as create and paste target the folder being displayed).
At this point `streaming_listing` is set, and on completion `handle_list_dir_complete` looks at
`early_committed` and **intentionally skips** `commit_navigation()` (to avoid pushing the history twice).
On a route that does not render the first batch (a background tab, for example), the early commit does not happen, and the
`commit_navigation()` on completion is the only commit point.

```mermaid
sequenceDiagram
    participant UI as Presentation<br/>(Navigation/DirectoryListing<br/>Controller)
    participant Job as Application<br/>(JobManager / ListDirectoryJob)
    participant Nav as Application<br/>(Navigator / FileSystemRouter)
    participant FS as Domain<br/>(FileSystem trait)
    participant Impl as Infrastructure<br/>(LocalFileSystem etc.)

    UI->>Nav: prepare_set_path(path)
    Nav->>Nav: Resolve the FS with the SchemeProvider registry
    Nav-->>UI: NavigationRequest (with the resolved fs bundled)
    UI->>Job: Submit the enumeration job to the Concurrent lane
    Job->>FS: list_directory(path, sink, cancel)
    FS->>Impl: Call the implementation
    Impl-->>Job: sink.push_batch(Vec<FileItem>) one or more times

    Job-->>UI: ListDirPartial (NavCommit bundled with the first batch)
    alt Active visible tab (displays progressively)
        UI->>Nav: Early commit with begin_navigation(commit)
        UI->>UI: Swap the model; later batches are appended
        Job-->>UI: ListDirComplete
        UI->>UI: commit_navigation is skipped because of early_committed
    else Background tab etc. (does not render the first batch)
        Job-->>UI: ListDirComplete
        UI->>Nav: Commit with commit_navigation(prepared)
    end
    UI->>UI: Rebuild the final model from all items and repaint
```

### Executing a keyboard command

A key is resolved to a **command ID** from the pair of focus (scope) and key by the `BINDINGS` table (#878), and
`CommandHandler::handle` is **called directly** (#1896). This makes it merge into the **same** `CommandHandler` entry as commands coming from the menu and the command bar
(which arrive by `WM_COMMAND`).
The reason it does not send `WM_COMMAND` back to its own window is that the receiving arm would create a second
`&mut WindowState` from `GWLP_USERDATA`, which would overlap the exclusive reference to `state` that the key handling holds.
The first stroke of a two-stroke binding (`"X K" = "command"`, #1351) is received by
`KeyPrefixController` before a single-stroke lookup and goes into waiting; the second stroke ends in one of completion, cancellation, or an
undefined-binding toast.

```mermaid
sequenceDiagram
    participant WndProc as main_window.rs
    participant Key as keyboard/handler.rs
    participant Handler as command_handler.rs
    participant State as window_state.rs
    participant Job as job_manager.rs

    WndProc->>Key: handle_app_key_event(vkey)
    alt Waiting on a two-stroke binding, or on the first stroke (#1351)
        Key->>Key: KeyPrefixController holds the first stroke / completes or cancels on the second
    end
    Key->>Key: Resolve scope + key → command ID with BINDINGS
    Key->>Handler: Call CommandHandler::handle(command ID) directly (#1896)
    Handler->>State: Get state (selected files, etc.)
    Handler->>Job: Submit a job (request_* / submit)
    Job-->>State: Notify completion with AppMessage and update the UI
```

> Enter / Backspace / Tab / Esc and `/` `:` `S` (starting the Omnibar) need a cascade
> by focus context, so they are not in the binding table and are handled first in a special stage of `dispatch`.

---

## 6. Test Strategy

For the test policy, test categories and test-related files, see the [Developer Guide](development/guide.md).

---

## 7. Additional Resources

- [Overview](README.md) - Project overview and build steps
- [Feature Specification](specs/features.md) - File system support, execution model, etc.
- [UI Specification](specs/ui/components.md) - Window structure and component specifications
- [Command Specification](specs/operations/commands.md) - Meaning and behavior of each command
- [Key Bindings](specs/operations/keyboard.md) - List of keyboard shortcuts
- [Developer Guide](development/guide.md) - Coding conventions and test strategy
- [Unimplemented features](development/todo.md) - Only what is not implemented yet, and what was
  deliberately deferred with the reason

---

## 8. Current Status

*   **TODO/FIXME**: There are 0 `TODO` comments indicating unwired handling (the last one, attribute changes in the tree, was wired in #1620; timestamp changes are #1527). There are also 0 `FIXME`s.
*   **Module structure**: All modules have been migrated to the newer style that does not use `mod.rs`.
