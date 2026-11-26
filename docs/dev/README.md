# Developer Documentation

An index of the documents on NextFiler's design, implementation and development procedures.

Instructions for installing, operating and configuring the application are in the
[User Guide](../user/README.md). For the tech stack, build steps and project structure, see the
[Developer Guide](development/guide.md); for the list of supported features, see the
[Feature Specification](specs/features.md).

---

## Document list

### Overview

| Document                                        | Contents                           |
| ----------------------------------------------- | ---------------------------------- |
| [Architecture](architecture.md)                 | Design, layer structure, data flow |
| [Feature Specification](specs/features.md)      | File system support, execution model, etc. |
| [Developer Guide](development/guide.md)         | Coding conventions (layer dependency direction, path abstraction, error handling, i18n, async), Git workflow, CI, test strategy |
| [English Migration Policy](development/english_policy.md) | Scope and order of the move to English, handling of past records, how to translate (English) |
| [Localization Policy](development/localization_policy.md) | The UI languages added beyond Japanese and English, and how their catalogs are translated and kept up to date |
| [Glossary](glossary.md)                         | Japanese-English term correspondence and the translations not to use (English) |
| [CONTRIBUTING](../../CONTRIBUTING.md)           | How bugs are reported and Pull Requests are accepted (repository root) |
| [SECURITY](../../SECURITY.md)                   | How to report a vulnerability privately, and a summary of how credentials are stored (repository root) |
| [CHANGELOG](../../CHANGELOG.md)                 | The changes of each release; how it is updated is in the [Release Procedure](development/release.md#step-3-update-the-changelog) (repository root) |
| [Test Strategy in Detail](development/testing_strategy.md) | Test categories and how to write them |
| [Accessibility](development/accessibility.md)   | MSAA exposure and the status of owner-draw controls |
| [Measuring UI Thread Stalls](development/ui_thread_stall_measurement.md) | How to measure the time the application stops responding |
| [Driving View Rows from Outside](development/view_row_coordinates.md) | How to compute row coordinates in owner-draw views, and the observation points for the expanded result |
| [Release Procedure](development/release.md)     | Tagging and publishing the artifacts |
| [Supply-Chain Audit](development/supply_chain.md) | The `cargo deny` release gate, accepted advisories with their reasons, and the vendored C code in `-sys` crates |
| [Source Security Review](development/security_review.md) | The threat-driven review of the source: entry points per area, verdicts, filed findings and the hardening already in place |
| [Release Binary Hardening](development/release_hardening.md) | The exploit mitigations of the release exe (CFG, CET, ASLR, DEP, DLL search order), what is accepted, signing, checksums and the contents of the zip, with how to re-measure |
| [Pre-Publication Checklist](development/publishing.md) | Checking personal information, licenses and dependency notices; enabling the reporting channels right after publication |
| [Unimplemented Features](development/todo.md)   | Only what is not implemented yet, and what was deliberately deferred with the reason (implemented features are in the [feature list](specs/features.md)) |

### Operation and settings

| Document                                                  | Contents                           |
| --------------------------------------------------------- | ---------------------------------- |
| [Command Specification](specs/operations/commands.md)     | Meaning and behavior of each command |
| [Key Bindings](specs/operations/keyboard.md)              | Keyboard shortcuts                 |
| [Key Bindings Implementation Guide](development/keybindings_guide.md) | The binding table and how to add a key |
| [Incremental Search](specs/operations/incremental_search.md) | Prefix-match jump and the migemo specification |
| [Obtaining a migemo Dictionary](development/migemo_dictionary.md) | Why no dictionary is bundled, and how to choose one |
| [App Icon](development/app_icon.md)                       | Generating the .ico from the source SVG, embedding it, and the route each window takes to load it |
| [Dedicated Command Icons](development/command_icons.md)      | SVGs for commands Fluent cannot express: their origin and license, and how to add one |
| [Bookmarks](specs/operations/registered_folders.md)       | Registering and recalling bookmarks |
| [UAC Elevation](specs/operations/elevation.md)            | Writing to places that require administrator rights |
| [Job Management](specs/operations/jobs.md)                | Job states, the Job List, completed jobs, the attention request and the finish action |
| [User Commands](specs/operations/user_commands.md)        | Defining user commands, where they appear, aliases, argument macros, launching and `steps` |
| [Settings and Configuration](specs/operations/configuration.md) | Config structure, persistence, the settings dialog |
| [Config Migration](development/config_migration.md)       | Migration when the settings schema changes |

### UI

| Document                                            | Contents                             |
| --------------------------------------------------- | ------------------------------------ |
| [Components](specs/ui/components.md)                | Window structure and component specifications |
| [Layout](specs/ui/layout.md)                        | Placement of the elements on screen  |
| [ListView](specs/ui/listview.md)                    | The file list view                   |
| [TreeView](specs/ui/treeview.md)                    | The folder tree                      |
| [Tab Control](specs/ui/tab_control.md)              | Managing tabs                        |
| [Address Bar](specs/ui/address_bar.md)              | Path input and the Omnibar           |
| [Command Bar](specs/ui/toolbar.md)                  | The strip of command buttons at the top |
| [Drive Bar](specs/ui/drive_bar.md)                  | Choosing drives and clouds           |
| [Folder Bar](specs/ui/folder_bar.md)                | The permanent row of bookmark buttons |
| [Status Bar](specs/ui/status_bar.md)                | Selection count, size, messages      |
| [File Tags](specs/ui/tags.md)                       | Assigning, displaying and persisting colored tags |
| [Toast Notifications](specs/ui/toast_notification.md) | Temporary notifications            |
| [Theme](specs/ui/theme.md)                          | Dark mode and color tokens           |
| [Progress Dialog](specs/ui/dialogs/progress.md)     | Progress display for file operations |
| [Properties Dialog](specs/ui/dialogs/properties.md) | Displaying file properties           |
| [Manage Cloud Connections Dialog](specs/ui/dialogs/cloud_connections.md) | Listing, adding, editing and deleting the cloud bookmarks |
| [Home View](specs/ui/home_view.md)                  | The Home screen (owner-draw cards)   |
| [Preview Pane](specs/ui/preview_pane.md)            | The file preview side pane and its viewers |
| [Details Pane](specs/ui/info_pane.md)               | The Details tab: rows per selection, asynchronous metadata, common tags and tag chips |
| [Popup Menu](specs/ui/popup_menu.md)                | The owner-draw popup menu            |
| [Columns and Roles](development/columns_and_roles.md) | Column definitions and asynchronous role resolution |

### File systems

| Document                                                    | Contents                         |
| ----------------------------------------------------------- | -------------------------------- |
| [Path Handling](specs/filesystem/path_handling.md)          | Notation and normalization of `VirtualPath` |
| [VirtualPath](architecture/virtual_path.md)                 | Design of the path abstraction   |
| [Local File System Operations](specs/filesystem/local.md)   | The Windows API behind each local operation, the Recycle Bin, elevation, attributes, timestamps and links |
| [Shell Namespace](specs/filesystem/shell.md)                | This PC, the Recycle Bin, Network and `shell:` places: enumeration, item kinds, attributes, and how operations reach the real items |
| [Synced Folders](specs/filesystem/synced_folders.md)        | The `sync://` section: the folders of desktop sync clients, the source read for each client, sign-in states, merging, and why a synced folder cannot be moved |
| [SharePoint](specs/filesystem/sharepoint.md)                | SharePoint Online                |
| [OneDrive](specs/filesystem/onedrive.md)                    | OneDrive (Business and Personal) |
| [Google Drive](specs/filesystem/google_drive.md)            | Google Drive                     |
| [Dropbox](specs/filesystem/dropbox.md)                      | Dropbox                          |
| [Box](specs/filesystem/box.md)                              | Box                              |
| [pCloud](specs/filesystem/pcloud.md)                        | pCloud (token flow)              |
| [SMB](specs/filesystem/smb.md)                              | SMB shares                       |
| [SFTP](specs/filesystem/sftp.md)                            | SFTP (file transfer over SSH)    |
| [FTP / FTPS](specs/filesystem/ftp.md)                       | FTP and explicit FTPS            |
| [WebDAV](specs/filesystem/webdav.md)                        | WebDAV (`webdav://` / `davs://`) |
| [S3](specs/filesystem/s3.md)                                | Amazon S3 and S3-compatible storage (`s3://` / `s3http://`) |
| [Seafile](specs/filesystem/seafile.md)                      | Seafile libraries through the Web API (`seafile://` / `seafilehttp://`) |
| [MEGA](specs/filesystem/mega.md)                            | MEGA (mega.nz) through its API, decrypted on the device (`mega://`) |
| [WPD](specs/filesystem/wpd.md)                              | Phones and cameras (MTP/PTP, `wpd://`) |
| [Guide to Adding a Cloud FS](development/cloud_storage_providers.md) | Sharing cloud implementations and how to add one |
| [Chunked Upload](specs/operations/chunk_upload.md)          | Split transfer of large files    |
| [Archive Format Providers](development/archive_providers.md) | Archive support and how to add a format |
| [Search Backends](development/search_backends.md)           | Execution of `search://` and how to add a backend |
| [FS Implementation Requirements](development/filesystem_requirements.md) | The rules a `FileSystem` implementation must meet |

### Authentication

| Document                                  | Contents                         |
| ----------------------------------------- | -------------------------------- |
| [Authentication Overview](specs/auth/overview.md) | The whole picture of the authentication stack |
| [OAuth](specs/auth/oauth.md)              | The OAuth flow shared by all services |
| [Credentials](specs/auth/credentials.md)  | Protecting tokens and passwords  |

### Internals

| Document                                                 | Contents                           |
| -------------------------------------------------------- | ---------------------------------- |
| [File Operation Jobs](architecture/file_operation_jobs.md) | `JobManager` and the execution lanes |
| [Job Queue Visibility](architecture/job_queue_visibility.md) | The conclusion of the study on the list UI and lane splitting |
| [Async Message Flow](architecture/async_message_flow.md) | `AppMessage` and notifying the UI  |
| [Directory Watching](architecture/directory_watcher.md)  | Change detection and automatic refresh |
| [Undo / Redo](architecture/undo_redo.md)                 | Operation history and reverse operations |
| [Error Handling](architecture/error_handling.md)         | `AppError` and the presentation policy |
