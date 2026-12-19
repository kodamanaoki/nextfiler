use crate::domain::file_system::TransferPlacement::{Flat, Flatten, KeepFolders};
use crate::presentation::components::menu;
use crate::presentation::keyboard::binding;
use crate::presentation::windows::window_state::{
    MarkCopyController, MarkCopyDirection, MarkMemoryController, NavigationController,
    RolesController, StatusUiController, TagController, UserCommandController,
};
use crate::presentation::windows::window_state::{
    WindowState, file_execute_controller::FileExecuteController,
    file_operation_controller::FileOperationController,
    file_ops_properties::FilePropertiesController, layout_controller::LayoutController,
};
use windows::Win32::Foundation::{HWND, LRESULT};

pub struct FileOpsHandler;

dispatch_commands! {
    /// File operations, selection, marks, Undo/Redo.
    ///
    /// The menu / command bar / palette / keyboard bindings (#878) merge here with the same id.
    /// It used to synthesize an IDM→KeyEvent and send it back to the keyboard match, but now it
    /// calls the corresponding controller directly (synthesis removed, #878).
    FileOpsHandler(window, state, id_val);

    prelude {
        // The "New" templates (#884). The ids are not fixed but a dynamic band assigned in the
        // order of the template list, so they are converted back to an index and the same list is
        // looked up (the menu shows the first n entries of that list). Individual ids do not exist
        // as `IDM_*`, so they are handled here instead of in the table below (`HANDLED_IDS`).
        if let Some(index) = menu::shellnew_cmd_index(id_val) {
            FileOperationController::handle_create_from_template(state, index);
            return Some(LRESULT(0));
        }
        // The band of user-defined external commands (#867 / #1440) (`USER_CMD_FIRST`) is **not
        // handled here**.
        //
        // The ids in this band merely mirror the order index of the settings, so executing one
        // needs "the settings as they were when those ids were laid out". `WM_COMMAND` carries
        // only the id, so receiving it here would mean re-reading the settings, and if
        // `config.toml` was reordered while the menu was open, **an external process different
        // from the name the user saw and clicked would be launched** (PR #1733 review P2). The
        // popup returns the selected id synchronously, so a snapshot is carried over in the `data`
        // of `popup_host::with_state` and resolved with
        // `UserCommandController::entry_for_command_id` → `run_entry`. Therefore an id of this
        // band never appears in `WM_COMMAND`.
        // A user-defined command named from `[keybindings]` (#1344). This one can be carried by
        // `WM_COMMAND` because it is **the alias's slot, not the order index**. Which registration
        // it is may be looked up again here from the settings at that moment (an alias points to
        // the same registration even after reordering).
        if let Some(alias) = binding::user_command_alias(id_val) {
            UserCommandController::run_by_alias(state, &alias, window);
            return Some(LRESULT(0));
        }
        // Setting / clearing a file tag (#1317). This is also not a fixed id but a dynamic band
        // assigned in the order of the tag list, so it is converted back to an index and the same
        // list is looked up.
        if let Some(index) = menu::tag_cmd_index(id_val) {
            TagController::handle_toggle_tag(state, index);
            return Some(LRESULT(0));
        }
        let active_idx = state.ui.pane_manager.active_pane_index();
    }

    menu::IDM_DIR_NEW => {
        FileOperationController::handle_create_dir(window);
    }

    // Create a new folder + move the selected items (#1412). The same outcome as Shift+Enter in
    // the dialog; the only difference is that the checkbox is checked from the start.
    menu::IDM_DIR_NEW_WITH_SELECTION => {
        FileOperationController::handle_create_dir_with_selection(window);
    }

    menu::IDM_EDIT_COPY => {
        FileOperationController::handle_transfer_paths(state, window, false, Flat);
    }
    menu::IDM_EDIT_MOVE | menu::IDM_EDIT_CUT => {
        FileOperationController::handle_transfer_paths(state, window, true, Flat);
    }

    // Hierarchy-preserving copy / move (#1645). The destination is decided the same way as the
    // copy / move above; only the way of placing differs.
    menu::IDM_EDIT_COPY_KEEP_FOLDERS => {
        FileOperationController::handle_transfer_paths(state, window, false, KeepFolders);
    }
    menu::IDM_EDIT_MOVE_KEEP_FOLDERS => {
        FileOperationController::handle_transfer_paths(state, window, true, KeepFolders);
    }

    // Flatten copy / flatten move (#1479). The opposite direction to hierarchy-preserving: the
    // location is folded into the name and the items are carried directly under the destination.
    menu::IDM_EDIT_COPY_FLATTEN => {
        FileOperationController::handle_transfer_paths(state, window, false, Flatten);
    }
    menu::IDM_EDIT_MOVE_FLATTEN => {
        FileOperationController::handle_transfer_paths(state, window, true, Flatten);
    }

    // Copy / move under another name (#1473). Adds a "Name" row to the destination input dialog
    // and carries just one item.
    menu::IDM_EDIT_COPY_AS => {
        FileOperationController::handle_transfer_as(state, window, false);
    }
    menu::IDM_EDIT_MOVE_AS => {
        FileOperationController::handle_transfer_as(state, window, true);
    }

    // Filtered copy / move (#1451). Opens a popup to choose a saved filter, and proceeds to
    // `handle_transfer_filtered` with the chosen condition. **Open it only after posting**
    // (#1725).
    menu::IDM_EDIT_COPY_FILTERED | menu::IDM_EDIT_MOVE_FILTERED => {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, PopupMenuKind, post_app_message,
        };
        use crate::presentation::windows::window_state::saved_filter_menu::SavedFilterPurpose;
        let is_move = id_val == menu::IDM_EDIT_MOVE_FILTERED;
        post_app_message(
            window,
            AppMessage::ShowPopupMenu(PopupMenuKind::SavedFilter(SavedFilterPurpose::Transfer {
                is_move,
            })),
        );
    }

    // Copy / move with exclusion (#1406). Asks for an exclude pattern and carries only the items
    // that do not match it to the opposite pane. Even when the selection is empty, whether to
    // open the dialog at all is decided inside
    // `FileOperationController::handle_transfer_excluding`.
    menu::IDM_EDIT_COPY_EXCLUDING | menu::IDM_EDIT_MOVE_EXCLUDING => {
        FileOperationController::handle_transfer_excluding(
            state,
            window,
            id_val == menu::IDM_EDIT_MOVE_EXCLUDING,
        );
    }

    // Filtered delete (#2240). Opens a popup to choose a saved filter, and proceeds to
    // `handle_delete_filtered` with the chosen condition. **Open it only after posting** (#1725,
    // the same as filtered copy / move).
    menu::IDM_EDIT_DELETE_FILTERED => {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, PopupMenuKind, post_app_message,
        };
        use crate::presentation::windows::window_state::saved_filter_menu::SavedFilterPurpose;
        post_app_message(
            window,
            AppMessage::ShowPopupMenu(PopupMenuKind::SavedFilter(SavedFilterPurpose::Delete)),
        );
    }

    // Lift the contents of a folder (#1439).
    menu::IDM_EDIT_LIFT_CONTENTS => {
        FileOperationController::handle_lift_contents(state, window);
    }

    // Copy / cut to the clipboard (OS) (#872). A different action from the transfer between panes
    // above: it puts a shell-made IDataObject on OleSetClipboard and hands it to Explorer and the
    // like.
    menu::IDM_CLIPBOARD_COPY => {
        FileOperationController::handle_clipboard_transfer(state, window, false);
    }
    menu::IDM_CLIPBOARD_CUT => {
        FileOperationController::handle_clipboard_transfer(state, window, true);
    }
    // Paste from the clipboard (#873). Flows into the same transfer route as an external drop.
    menu::IDM_CLIPBOARD_PASTE => {
        FileOperationController::handle_clipboard_paste(state, window);
    }
    // Paste directly into the selected subfolder (#1501). It goes through the same implementation
    // as above, and only the destination becomes the folder selected in the list.
    menu::IDM_PASTE_INTO_FOLDER => {
        FileOperationController::handle_paste_into_folder(state, window);
    }
    // Paste from the clipboard history (#1433). Posts a list popup, puts the chosen generation on
    // the clipboard again, and pastes. **Open it only after posting** (#1725).
    menu::IDM_CLIPBOARD_PASTE_HISTORY => {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, PopupMenuKind, post_app_message,
        };
        post_app_message(
            window,
            AppMessage::ShowPopupMenu(PopupMenuKind::ClipboardHistory),
        );
    }

    // Batch file creation (#2678). Posts a dialog, and the delivery destination
    // (`BulkCreateController::open`) connects it to a job (the same type as creating a checksum
    // file).
    menu::IDM_FILE_BULK_CREATE => {
        use crate::presentation::windows::window_state::BulkCreateController;
        BulkCreateController::start(state, window, active_idx);
    }

    // Create a shortcut (`.lnk`) (#882). It merges into the same creation job as a Ctrl+Shift
    // drop (#590), and only the destination is fixed to the current location of the active pane.
    menu::IDM_FILE_CREATE_SHORTCUT => {
        FileOperationController::handle_create_shortcuts(state);
    }

    // Create a link (symbolic link / hard link / junction) (#1342). The destination and the kind
    // are asked in the posted input dialog, and the delivery destination (`open_create_links`)
    // connects them to a job.
    menu::IDM_FILE_CREATE_LINK => {
        FileOperationController::handle_create_links(state, window);
    }

    // Open a terminal here (#877). The target is the current folder; the selected items are not
    // looked at.
    menu::IDM_TOOLS_OPEN_TERMINAL => {
        FileExecuteController::open_terminal_here(state, window);
    }

    // Open a terminal here as administrator (#1360). The target is the current folder, the same as
    // the ordinary version.
    menu::IDM_TOOLS_OPEN_TERMINAL_ADMIN => {
        FileExecuteController::open_admin_terminal_here(state, window);
    }

    // Open in Explorer (#1360). The target is the current folder; the selected items are not
    // looked at.
    menu::IDM_TOOLS_OPEN_IN_EXPLORER => {
        FileExecuteController::open_in_explorer_here(state, window);
    }

    // Safely remove a drive (#1495). The target is the drive that holds the current folder; the
    // selected items are not looked at. Every entry point of removal merges into
    // `EjectController::start`.
    menu::IDM_EJECT_DRIVE => {
        crate::presentation::windows::window_state::EjectController::eject_current_drive(
            state, window,
        );
    }

    // Mount / unmount a folder to a drive letter (#1414). The target is the current folder; the
    // selected items are not looked at. Mount goes through `AppMessage::MountFolderRequested` and
    // unmount through `UnmountDriveRequested`, and both enter the single merge point of
    // `DriveMountController`.
    menu::IDM_MOUNT_AS_DRIVE => {
        crate::presentation::windows::window_state::DriveMountController::mount_current_folder(
            state, window,
        );
    }
    menu::IDM_UNMOUNT_DRIVE => {
        crate::presentation::windows::window_state::DriveMountController::unmount_current_drive(
            state, window,
        );
    }

    // Mapping and disconnecting a network drive (an OS network connection) (#1378). Not the same
    // thing as the connection management of #1329 (saved connections inside the app). Mapping
    // posts and opens the OS standard dialog, and disconnecting goes through
    // `DisconnectNetworkDriveRequested` and merges into `NetworkDriveController::disconnect`.
    menu::IDM_MAP_NETWORK_DRIVE => {
        crate::presentation::windows::window_state::NetworkDriveController::map_from_current(
            state, window,
        );
    }
    menu::IDM_DISCONNECT_NETWORK_DRIVE => {
        crate::presentation::windows::window_state::NetworkDriveController::disconnect_current_drive(
            state, window,
        );
    }

    // The launcher of user-defined external commands (#867). Builds the popup from the settings at
    // the time of pressing, and launches the chosen registration by the same route as the dynamic
    // band above.
    //
    // **Open it only after posting** (#1725). We are holding `&mut WindowState` here, and the
    // popup's modal loop would overlap that borrow.
    menu::IDM_TOOLS_USER_COMMANDS => {
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu(
                crate::presentation::windows::main_window::app_message::PopupMenuKind::UserCommandLauncher,
            ),
        );
    }

    // File verification (#643). Submits a calculation job and connects to the result dialog on
    // the completion notification (the same type as #940).
    menu::IDM_TOOLS_FILE_VERIFY => {
        use crate::presentation::windows::window_state::FileVerifyController;
        FileVerifyController::start(state, active_idx);
    }

    // Creating a checksum file and bulk verification (#1391). Creation posts an options dialog,
    // and verification submits a job and connects to the result dialog on the completion
    // notification (the same type as file verification).
    menu::IDM_TOOLS_CREATE_CHECKSUM => {
        use crate::presentation::windows::window_state::ChecksumController;
        ChecksumController::start_create(state, window, active_idx);
    }
    menu::IDM_TOOLS_VERIFY_CHECKSUM => {
        use crate::presentation::windows::window_state::ChecksumController;
        ChecksumController::start_verify(state, active_idx);
    }

    // Bulk conversion of the character encoding and line endings of text (#1369). Submits a
    // detection job and connects to the dialog → conversion job on the completion notification
    // (the same type as filtered delete #2240).
    menu::IDM_TOOLS_CONVERT_TEXT => {
        use crate::presentation::windows::window_state::TextConvertController;
        TextConvertController::start(state, active_idx);
    }

    // Rotating the image file itself (#2016). Checks the target and the location, submits a
    // rotation job, and connects to the count and the re-encode confirmation on the completion
    // notification.
    menu::IDM_TOOLS_ROTATE_IMAGE_LEFT => {
        use crate::application::image_rotate::QuarterTurn;
        use crate::presentation::windows::window_state::ImageRotateController;
        ImageRotateController::start(state, active_idx, QuarterTurn::CounterClockwise);
    }
    menu::IDM_TOOLS_ROTATE_IMAGE_RIGHT => {
        use crate::application::image_rotate::QuarterTurn;
        use crate::presentation::windows::window_state::ImageRotateController;
        ImageRotateController::start(state, active_idx, QuarterTurn::Clockwise);
    }

    // Automatic sorting into folders with similar names (#1368). Fixes the targets, candidates and
    // destinations at the time of pressing, and connects to preview dialog → the merge point of
    // ordinary transfers.
    menu::IDM_TOOLS_SORT_SIMILAR => {
        FileOperationController::handle_similar_sort(state, window);
    }

    // Compare with the diff tool (#1382). Choosing the targets and launching are done by
    // `DiffController`.
    menu::IDM_TOOLS_EXTERNAL_DIFF => {
        use crate::presentation::windows::window_state::DiffController;
        DiffController::run(state, window);
    }

    // Folder size calculation (#39). Submits a scan job and receives the progress and the result
    // through a dedicated notification.
    menu::IDM_TOOLS_FOLDER_SIZE => {
        use crate::presentation::windows::window_state::FolderSizeController;
        FolderSizeController::start(state, active_idx);
    }

    // Disk usage calculation (#1481). The scan is the same, and it also computes the allocated
    // size (a hard link is counted once).
    menu::IDM_TOOLS_FOLDER_SIZE_ON_DISK => {
        use crate::presentation::windows::window_state::FolderSizeController;
        FolderSizeController::start_on_disk(state, active_idx);
    }

    // File type summary (#1467). It only folds the already enumerated items, so no job is needed,
    // but **open it only after posting** (#1957). This arm is holding `&mut WindowState`, and the
    // dialog's modal loop would overlap that borrow. The tally is finished here and only the
    // values are carried — so that the promise that the list and selection at the time of
    // pressing are the target is not broken in the gap before delivery.
    menu::IDM_TOOLS_FILE_TYPE_SUMMARY => {
        Self::open_file_type_summary(state, window, active_idx);
    }

    // Export of the file list (#1366). The target is fixed here, and the dialog is opened after
    // posting (#1957; both the options and the choice of the save destination run a modal loop).
    menu::IDM_TOOLS_EXPORT_LIST => {
        use crate::presentation::windows::window_state::ListExportController;
        ListExportController::start(state, window, active_idx);
    }

    // Search for duplicate files (#879). Submits a scan job and connects to the result dialog →
    // deletion on the completion notification.
    menu::IDM_TOOLS_FIND_DUPLICATES => {
        use crate::presentation::windows::window_state::DuplicateFinderController;
        DuplicateFinderController::start(window);
    }

    // Text copy of a path / name (#863). Whereas the 2 above put the real entities on the
    // clipboard, this puts only a string.
    menu::IDM_COPY_PATH => {
        use crate::presentation::itemviews::clipboard::path_text::{PathFormatter, PathTextKind};
        FileOperationController::handle_copy_path_text(
            state,
            window,
            PathTextKind::Full,
            &PathFormatter::native(),
        );
    }
    menu::IDM_COPY_NAME => {
        use crate::presentation::itemviews::clipboard::path_text::{PathFormatter, PathTextKind};
        FileOperationController::handle_copy_path_text(
            state,
            window,
            PathTextKind::Name,
            &PathFormatter::native(),
        );
    }
    menu::IDM_COPY_PARENT_PATH => {
        use crate::presentation::itemviews::clipboard::path_text::{PathFormatter, PathTextKind};
        FileOperationController::handle_copy_path_text(
            state,
            window,
            PathTextKind::Parent,
            &PathFormatter::native(),
        );
    }

    // Format variants of copying the full path (#1413). The target is the same as `IDM_COPY_PATH`
    // and only the spelling differs, so it is assembled in the single place
    // `handle_copy_path_format`, including the resolver function for 8.3.
    menu::IDM_COPY_PATH_QUOTED => {
        use crate::presentation::itemviews::clipboard::path_text::PathFormat;
        FileOperationController::handle_copy_path_format(state, window, PathFormat::Quoted);
    }
    menu::IDM_COPY_PATH_FORWARD_SLASH => {
        use crate::presentation::itemviews::clipboard::path_text::PathFormat;
        FileOperationController::handle_copy_path_format(state, window, PathFormat::ForwardSlash);
    }
    menu::IDM_COPY_PATH_DOUBLE_BACKSLASH => {
        use crate::presentation::itemviews::clipboard::path_text::PathFormat;
        FileOperationController::handle_copy_path_format(
            state,
            window,
            PathFormat::DoubleBackslash,
        );
    }
    menu::IDM_COPY_PATH_EXTENDED => {
        use crate::presentation::itemviews::clipboard::path_text::PathFormat;
        FileOperationController::handle_copy_path_format(state, window, PathFormat::Extended);
    }
    menu::IDM_COPY_PATH_SHORT => {
        use crate::presentation::itemviews::clipboard::path_text::PathFormat;
        FileOperationController::handle_copy_path_format(state, window, PathFormat::Short83);
    }

    // Copy of the folder structure (#1365). The enumeration is a job, and what puts it on the
    // clipboard is the completion notification.
    menu::IDM_COPY_DIR_TREE => {
        FileOperationController::handle_copy_dir_tree(state);
    }

    menu::IDM_EDIT_DELETE => {
        FileOperationController::handle_delete_paths(state, window);
    }

    menu::IDM_EDIT_DELETE_PERMANENT => {
        FileOperationController::handle_delete_paths_permanently(state, window);
    }

    // ===== List file operations given by the keyboard bindings (#878) =====
    menu::IDM_FILE_NEW => {
        FileOperationController::handle_create_file(state, active_idx, window);
    }
    menu::IDM_FILE_EDIT => {
        FileExecuteController::handle_edit_file(state, active_idx, window);
    }
    menu::IDM_FILE_INFO => {
        FilePropertiesController::handle_show_file_properties(state, active_idx, window);
    }
    menu::IDM_FILE_DUPLICATE => {
        // It only submits the resolution of a unique name, so `window` is not needed (the input
        // dialog opens after receiving the completion notification of the resolution. #1087).
        FileOperationController::handle_duplicate_file(state, active_idx);
    }
    menu::IDM_FILE_EXECUTE => {
        FileExecuteController::handle_execute_file(state, active_idx, window);
    }
    menu::IDM_FILE_VIEW => {
        FileExecuteController::handle_view_file(state, active_idx, window);
    }
    menu::IDM_FILE_COMPRESS => {
        FileOperationController::handle_compress_paths(state, window);
    }
    menu::IDM_FILE_EXTRACT => {
        FileOperationController::handle_extract_paths(state, window);
    }
    menu::IDM_FILE_SPLIT => {
        FileOperationController::handle_split_file(state, window);
    }
    menu::IDM_FILE_JOIN => {
        FileOperationController::handle_join_files(state, window);
    }
    menu::IDM_FILE_TIMESTAMP => {
        FilePropertiesController::handle_update_timestamp(state, active_idx, window);
    }
    // Unblock (#1373).
    menu::IDM_FILE_UNBLOCK => {
        FilePropertiesController::handle_unblock(state, active_idx, window);
    }
    menu::IDM_PIN_FOLDER => {
        FileOperationController::handle_toggle_pinned_folder(state, window);
    }
    menu::IDM_TRANSFER_REGISTERED_COPY => {
        FileOperationController::handle_transfer_to_registered_folder(state, window, false);
    }
    menu::IDM_TRANSFER_REGISTERED_MOVE => {
        FileOperationController::handle_transfer_to_registered_folder(state, window, true);
    }
    menu::IDM_TRANSFER_CASCADE_COPY => {
        FileOperationController::handle_transfer_to_cascade_menu(state, window, false);
    }
    menu::IDM_TRANSFER_CASCADE_MOVE => {
        FileOperationController::handle_transfer_to_cascade_menu(state, window, true);
    }

    // ===== Tree-focus versions (#878). The tree's selected path is the target. No-op when no path
    // is selected. =====
    menu::IDM_TREE_INFO => {
        // Resolving the target node and its FS is on the controller side (#1123). The tree can
        // point at a node of a different FS from the pane, so the FS has to be looked up from the
        // node's `VirtualPath`.
        FilePropertiesController::handle_show_tree_properties(state, window);
    }
    menu::IDM_TREE_ATTRIBUTES => {
        // As on the timestamp side, resolving the target node, its FS and the path form is on the
        // controller side (#1620 / #1545). The route that passed a lossy path has been removed
        // from this entry point.
        FilePropertiesController::handle_show_tree_attributes(state, window);
    }
    menu::IDM_TREE_TIMESTAMP => {
        // Resolving the target node, its FS and the path form is on the controller side
        // (#1527 / #1545). The tree can point at a node of a different FS from the pane, and what
        // may be passed to an FS is only a path in the boundary form.
        FilePropertiesController::handle_update_tree_timestamp(state, window);
    }

    // ===== Selection operations (#878) =====
    menu::IDM_SELECT_TOGGLE => {
        Self::toggle_selection_and_advance(state);
    }
    menu::IDM_SELECT_ALL_TOGGLE => {
        Self::toggle_select_all(state);
    }

    // Mark by pattern in bulk (#860). `G` enters the Omnibar's mark mode and marks the matching
    // rows with the confirmed pattern. `Shift+Home` inverts. The toggle of the previous pattern
    // gave up its default key (`End`) in #1525, so it is started from the menu / palette /
    // `[keybindings]`.
    menu::IDM_MARK_PATTERN => {
        use crate::presentation::windows::window_state::OmnibarController;
        OmnibarController::activate_mark(state, window);
    }
    // Named presets (#1487). The candidates are **fixed here** and then posted — if the receiving
    // side re-read the settings, a change of the settings while the popup is open would mark with
    // a different pattern from the chosen one (the same way of breaking as #1440 / #1358). When
    // there are 0 registrations, it tells the user without opening (an empty popup is read as
    // "broken").
    menu::IDM_MARK_PATTERN_PRESET => {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };
        use crate::presentation::windows::window_state::OmnibarController;
        use crate::presentation::windows::window_state::mark_preset_menu::MarkPresetRequest;

        let presets = OmnibarController::resolve_mark_presets(state);
        if presets.is_empty() {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!("toast-mark-preset-none")));
            }
        } else {
            post_app_message(window, AppMessage::ShowMarkPresetMenu(MarkPresetRequest { presets }));
        }
    }
    menu::IDM_MARK_PATTERN_TOGGLE => {
        use crate::presentation::windows::window_state::OmnibarController;
        OmnibarController::toggle_mark_with_last_pattern(state);
    }
    // Folder comparison mark (#861). Matches against the opposite pane and marks the differences
    // chosen in the condition dialog.
    menu::IDM_COMPARE_MARK => {
        use crate::presentation::windows::window_state::FolderCompareController;
        FolderCompareController::mark_differences(window);
    }
    // Folder sync (#940). Submits a scan job and connects to preview → execution on the
    // completion notification.
    menu::IDM_FOLDER_SYNC => {
        use crate::presentation::windows::window_state::FolderSyncController;
        FolderSyncController::start(state);
    }
    menu::IDM_MARK_INVERT => {
        if let Some(pane) = state.ui.pane_manager.panes.get(active_idx)
            && let Some(lv) = &pane.active_tab().list_view
        {
            lv.invert_checks();
        }
        StatusUiController::update_status_bar(state);
    }
    menu::IDM_MARK_RESTORE => {
        MarkMemoryController::restore(state);
        StatusUiController::update_status_bar(state);
    }
    menu::IDM_MARK_TO_END => {
        if let Some(pane) = state.ui.pane_manager.panes.get(active_idx)
            && let Some(lv) = &pane.active_tab().list_view
        {
            lv.mark_to_end();
        }
        StatusUiController::update_status_bar(state);
    }
    menu::IDM_MARK_TO_START => {
        if let Some(pane) = state.ui.pane_manager.panes.get(active_idx)
            && let Some(lv) = &pane.active_tab().list_view
        {
            lv.mark_to_start();
        }
        StatusUiController::update_status_bar(state);
    }
    menu::IDM_MARK_RANGE_FROM_LAST => {
        let applied = state
            .ui
            .pane_manager
            .panes
            .get(active_idx)
            .and_then(|pane| pane.active_tab().list_view.as_ref())
            .map(|lv| lv.mark_range_from_anchor())
            .unwrap_or(false);
        if !applied {
            use crate::presentation::components::toast_notification::ToastOptions;
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!("toast-mark-range-no-anchor")));
            }
        }
        StatusUiController::update_status_bar(state);
    }
    // Mark the same kind (#1459 M2). Name identity follows the rule of the folder shown in the
    // active pane (#3396).
    menu::IDM_MARK_SAME_EXTENSION | menu::IDM_MARK_SAME_BASENAME => {
        use crate::presentation::itemviews::controller::SimilarKind;
        let kind = if id_val == menu::IDM_MARK_SAME_EXTENSION {
            SimilarKind::Extension
        } else {
            SimilarKind::BaseName
        };
        let matched = state.ui.pane_manager.panes.get(active_idx).and_then(|pane| {
            let case = MarkCopyController::similar_rule(state, active_idx);
            pane.active_tab()
                .list_view
                .as_ref()
                .and_then(|lv| lv.mark_similar(kind, case))
        });
        if matched.is_none() {
            use crate::presentation::components::toast_notification::ToastOptions;
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!("toast-mark-similar-no-cursor")));
            }
        }
        StatusUiController::update_status_bar(state);
    }
    // Copying the marks to the opposite pane (#1459 M3). Name identity follows the stricter rule
    // of the two folders shown (#3392).
    menu::IDM_MARK_COPY_TO_OTHER => {
        MarkCopyController::copy_marks(state, MarkCopyDirection::ToOther);
    }
    menu::IDM_MARK_COPY_FROM_OTHER => {
        MarkCopyController::copy_marks(state, MarkCopyDirection::FromOther);
    }

    menu::IDM_EDIT_RENAME => {
        FileOperationController::handle_rename_path(state, window);
    }

    // Inline rename with `F2` (#899). When editing in place cannot be started, it falls back to
    // `handle_rename_path` (the dialog).
    menu::IDM_EDIT_RENAME_INLINE => {
        FileOperationController::handle_inline_rename(state, window);
    }

    // Batch rename (#935). Whereas `IDM_EDIT_RENAME` branches on the number of selected items,
    // this one always opens the batch dialog even for a single selected item (the explicit route
    // from the menu and the command palette).
    menu::IDM_BATCH_RENAME => {
        FileOperationController::handle_batch_rename(state, window);
    }

    // Select all (#677). Executed with the same ID from the menu, the "…" of the command bar and
    // the command palette (`in_palette: true` in the registry).
    menu::IDM_EDIT_SELECT_ALL => {
        if let Some(pane) = state.ui.pane_manager.panes.get(active_idx)
            && let Some(lv) = &pane.active_tab().list_view
        {
            lv.select_all(true);
        }
        StatusUiController::update_status_bar(state);
    }

    menu::IDM_EDIT_UNDO => {
        crate::presentation::windows::window_state::UndoController::perform_undo(state, window);
    }

    menu::IDM_EDIT_REDO => {
        crate::presentation::windows::window_state::UndoController::perform_redo(state, window);
    }

    menu::IDM_EDIT_UNDO_HISTORY => {
        // Undo history (#1463). Post it instead of opening — the reason is the same as the
        // `IDM_TOOLS_NOTIFICATIONS` arm in `view.rs` (do not run a modal loop inside a borrow).
        crate::presentation::command_handler::network::NetworkHandler::post_modal(
            window,
            crate::presentation::windows::main_window::app_message::ModalDialogKind::UndoHistory,
        );
    }

    menu::IDM_FILE_PROPERTIES => {
        FilePropertiesController::handle_show_properties(state, active_idx, window);
    }

    menu::IDM_TOGGLE_REGISTERED_FOLDER => {
        FileOperationController::handle_toggle_registered_folder(state, window);
    }

    menu::IDM_TOGGLE_REGISTERED_FOLDER_ITEM => {
        FileOperationController::handle_toggle_registered_folder_item(state, window);
    }

    menu::IDM_TOGGLE_PINNED_ITEM => {
        FileOperationController::handle_toggle_pinned_item(state, window);
    }

    menu::IDM_TAGS_MANAGE => {
        TagController::handle_manage_tags(state, window);
    }

    menu::IDM_TAGS_RULES => {
        TagController::handle_tag_rules(state, window);
    }

    menu::IDM_TAGS_SWEEP => {
        TagController::handle_sweep_missing(state, window);
    }

    // The quick tag assignment popup (#1410). **Open it only after posting** (#1725) — we are
    // holding `&mut WindowState` here, and the popup's modal loop would overlap that borrow.
    menu::IDM_TAGS_QUICK => {
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu(
                crate::presentation::windows::main_window::app_message::PopupMenuKind::TagQuickAssign,
            ),
        );
    }

    // Remove all tags from the selected items (#1410).
    menu::IDM_TAGS_CLEAR => {
        TagController::handle_clear_tags(state);
    }

    // Gather the selected items into a new temporary tag (#1769).
    menu::IDM_TAGS_NEW_TEMPORARY => {
        TagController::handle_new_temporary_tag(state);
    }

    menu::IDM_UNPIN => {
        FileOperationController::handle_unpin_tree_node(state, window);
    }

    menu::IDM_EDIT_RESTORE => {
        FileOperationController::handle_restore_items(state, window);
    }

    menu::IDM_EDIT_RESTORE_ALL => {
        FileOperationController::handle_restore_all_items(state, window);
    }

    menu::IDM_EDIT_EMPTY_RECYCLE_BIN => {
        FileOperationController::handle_empty_recycle_bin(state, window);
    }

    menu::IDM_GO_VIRTUAL_TRASH => {
        FileOperationController::handle_go_virtual_trash(state, window);
    }
    menu::IDM_GO_RECYCLE_BIN => {
        FileOperationController::handle_go_recycle_bin(state, window);
    }

    // The list is opened by posting (#1942). This arm holds `&mut WindowState`, so running a modal
    // loop would overlap the borrow created by the re-entered `wnd_proc`.
    menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG => {
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowModalDialog(
                crate::presentation::windows::main_window::app_message::ModalDialogKind::RegisteredFolders,
            ),
        );
    }
}

impl FileOpsHandler {
    /// Opens the list of bookmarks (the delivery destination of
    /// [`ModalDialogKind::RegisteredFolders`], #1942).
    ///
    /// The borrow has 3 segments (the same form as `popup_host`):
    /// 1. **Before opening** — take the list's management object and the font **by value**.
    /// 2. **During the modal loop** — zero borrows.
    /// 3. **After closing** — re-acquire, save the changes, and navigate to the chosen location.
    ///
    /// [`ModalDialogKind::RegisteredFolders`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::RegisteredFolders
    ///
    /// # Safety
    ///
    /// Call this from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_registered_folders(window: HWND) {
        use crate::presentation::windows::window_state::popup_host;

        // Segment 1.
        let Some((manager, h_font, dialog_service)) = (unsafe { popup_host::state_of(window) })
            .map(|state| {
                (
                    state.services.registered_folder_manager.clone(),
                    state.ui.theme_state.h_font.unwrap_or_default(),
                    state.services.dialog_service.clone(),
                )
            })
        else {
            return;
        };
        // Segment 2.
        let (nav_path, changed) =
            dialog_service.show_registered_folder_dialog(window, manager, h_font, None);
        // Segment 3.
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if changed {
            LayoutController::save_config(state, None);
        }

        // For navigation, [Browse Tree…] is not shown (`action_label` is `None`), so `Cascade`
        // never arrives (#1359).
        if let Some(
            crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Path(
                path_str,
            ),
        ) = nav_path
        {
            let path = crate::domain::virtual_path::VirtualPath::from_string(&path_str);
            // Re-read the active pane **after** the dialog is closed (with the value from before
            // opening, it would be mixed up if it was switched during the modal loop).
            let active_idx = state.ui.pane_manager.active_pane_index();
            NavigationController::navigate_to_path(
                state,
                window,
                active_idx,
                path,
                Some(String::new()),
            );
        }

        LayoutController::restore_active_pane_focus(state);
    }
}

impl FileOpsHandler {
    /// Builds the tally for the file type summary (#1467) and posts it.
    ///
    /// **The target is fixed here.** The tally only folds the already enumerated items (no I/O;
    /// the amount scanned is as many as the displayed items), so it finishes synchronously on the
    /// UI thread and there is no reason to wait for delivery. Conversely, recounting at the
    /// delivery destination could count **a different list** because of an enumeration completing
    /// between the post and the delivery.
    ///
    /// When there is nothing to count, it answers with a toast instead of opening — because it
    /// would be an operation that merely closes an empty table (the same judgment as duplicate
    /// file search #879 / file verification #643).
    pub(crate) fn open_file_type_summary(state: &mut WindowState, window: HWND, pane_index: usize) {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };

        match Self::file_type_summary_modal(state, pane_index) {
            Some(kind) => {
                post_app_message(window, AppMessage::ShowModalDialog(kind));
            }
            None => {
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::info(crate::fl!(
                        "toast-file-type-summary-none"
                    )));
                }
            }
        }
    }

    /// Builds the material to post (#1467, pure). `None` if there is nothing to count.
    ///
    /// It is split out of [`open_file_type_summary`](Self::open_file_type_summary) because this
    /// delivery destination **cannot be driven from the scaffold** (it runs `run_modal_loop` in
    /// its own window, so it is listed in `cannot_pump` of `crate::tests::modal_pump`). For an
    /// entry point that goes through a delivery destination that cannot be driven, the side that
    /// builds the material is pinned by tests — otherwise there would be no way to check "did it
    /// count and carry the list and selection correctly".
    pub(crate) fn file_type_summary_modal(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<crate::presentation::windows::main_window::app_message::ModalDialogKind> {
        use crate::presentation::windows::main_window::app_message::ModalDialogKind;

        let (all, selected) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|pane| pane.active_tab().list_view.as_ref())
            .map(|lv| lv.file_type_summaries())?;
        // "Only the selection is counted" never happens (the selection is a subset of the list),
        // so if the whole list is empty, there is nothing.
        if all.is_empty() {
            return None;
        }
        Some(ModalDialogKind::FileTypeSummary {
            all: Box::new(all),
            selected: selected.map(Box::new),
        })
    }

    /// `Space` ([`menu::IDM_SELECT_TOGGLE`]): toggles the selection of the focused item and
    /// advances the focus to the next item. The parent directory (`..`) is not toggled. On a
    /// focused group heading it collapses / expands that group instead (#3122).
    fn toggle_selection_and_advance(state: &mut WindowState) {
        use crate::domain::file_system::FileType;
        let active_idx = state.ui.pane_manager.active_pane_index();
        // On a group heading `Space` collapses / expands the group, as `Enter` does (#3122). In
        // the grid, ↑ / ↓ onto a heading keep the item the cursor left as the current row, so
        // without this the item behind the heading would be marked and the cursor would advance.
        let toggled_group = state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .list_view
            .as_ref()
            .is_some_and(|lv| lv.toggle_focused_group());
        if toggled_group {
            // The view does not send `ILVN_GROUP_CHANGED` from this route (the borrow of
            // `WindowState` is held), so do here what that notification does: the visible set
            // and its order changed.
            RolesController::resync_role_items_for_pane(state, active_idx);
            return;
        }
        if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .list_view
            && let Some(index) = lv.get_focused_item_index()
        {
            let is_parent_dir = lv
                .item_at(index as usize)
                .map(|item| item.file_type == FileType::ParentDir)
                .unwrap_or(false);

            if !is_parent_dir {
                lv.toggle_selection(index);

                let next_index = index + 1;
                if next_index < lv.get_item_count() {
                    lv.remove_selection_and_focus(index);
                    lv.set_selected_item(next_index);
                    lv.ensure_visible(next_index);
                }
            }
        }
        // One move is one row, but the view does not notify the parent of this programmatic
        // scroll, so the submitted visible range stays at the initial position. Holding down the
        // bottom edge with repeated presses leaves the rows beyond the buffer
        // (`DEFAULT_VIEWPORT_BUFFER`) as provisional icons (#1116).
        RolesController::update_roles_viewport_for_active_tab(state, active_idx);
    }

    /// `Home` ([`menu::IDM_SELECT_ALL_TOGGLE`]): toggles select all and deselect all (deselect all
    /// if anything is already selected, otherwise select all).
    fn toggle_select_all(state: &mut WindowState) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .list_view
        {
            let count = lv.get_item_count();
            if count > 0 {
                let any_checked = lv.has_any_checked();
                lv.select_all(!any_checked);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, icon_role_submitted, seed_list_with_viewport,
    };
    use std::path::PathBuf;

    /// When the bottom edge is held down with repeated `Space` presses, the role resolution of
    /// the rows that appear as the view scrolls down is submitted (#1116).
    ///
    /// One move is one row, so it is within the buffer (`DEFAULT_VIEWPORT_BUFFER` = 10 items),
    /// but **the submitted visible range itself does not move**, so advancing beyond 10 rows
    /// leaves provisional icons. "It is one row at a time, so the harm is small" does not hold.
    #[test]
    fn space_advance_submits_role_resolve_for_rows_scrolled_into_view() {
        let mut state = create_test_state();
        let items: Vec<FileItem> = (0..100)
            .map(|i| {
                let name = format!("f{i:03}.txt");
                FileItem::new(
                    name.clone(),
                    PathBuf::from(format!("C:\\{name}")),
                    FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        // The window is the first 10 rows. The seeded range is 0..20 (10 visible + 10 buffer).
        let viewport = seed_list_with_viewport(&mut state, items, 10);
        // Put the cursor on the bottom edge (display index 9).
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.set_selected_item(9);
        }
        assert!(
            !icon_role_submitted(&state, 24),
            "precondition: display index 24 is outside the seed range (0..20) and not submitted"
        );

        // Advance 5 times → the window goes down to [5, 15).
        for _ in 0..5 {
            FileOpsHandler::toggle_selection_and_advance(&mut state);
        }

        assert_eq!(
            *viewport.lock().unwrap(),
            Some((5, 15)),
            "precondition: the window goes down with consecutive advances"
        );
        assert!(
            icon_role_submitted(&state, 24),
            "rows that enter the visible range by advancing also get role resolution (#1116)"
        );
    }
}
