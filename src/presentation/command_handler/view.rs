use crate::presentation::components::menu;
use crate::presentation::dialogs::settings_dialog::SettingsDialog;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, PopupMenuKind, post_app_message,
};
use crate::presentation::windows::window_state::popup_host;
use crate::presentation::windows::window_state::{NavigationController, ViewSettingsController};
use crate::presentation::windows::window_state::{
    WindowState, layout_controller::LayoutController,
};
use windows::Win32::Foundation::{HWND, LRESULT};

pub struct ViewHandler;

dispatch_commands! {
    /// View (pane layout / columns / preview) and settings / help.
    ViewHandler(window, state, id_val);

    menu::IDM_SETTINGS_OPEN => {
        // Open it only after posting (#1940). This arm is holding `&mut WindowState`, and the
        // dialog's modal loop would overlap that borrow. The same goes for the dialogs below.
        Self::post_modal(window, ModalDialogKind::Settings);
    }

    menu::IDM_SETTINGS_EXPORT => {
        // Exporting the whole set of settings (#1504). It shares the same flow as the panel of the
        // settings dialog.
        //
        // **Open it only after posting** (#1957). `IFileSaveDialog::Show` also delivers the
        // `AppMessage` already posted to the `wnd_proc` of the same thread from inside the OS, so
        // it would overlap the `&mut WindowState` this arm holds (the same reason as
        // `IDM_SETTINGS_OPEN` just above).
        Self::post_modal(window, ModalDialogKind::SettingsExport);
    }

    menu::IDM_SETTINGS_IMPORT => {
        // Importing the whole set of settings (#1504). Applying is posted after the import has
        // finished (see the doc of `settings_transfer::run_import`). Opening itself is also posted
        // (#1957).
        Self::post_modal(window, ModalDialogKind::SettingsImport);
    }

    menu::IDM_HELP_SHORTCUTS => {
        // The keyboard shortcut list (#906, `F1` / help menu / command palette). Its contents are
        // built every time from the binding table and the command registry, so every time it is
        // opened it shows the current bindings (including `[keybindings]` in `config.toml`).
        Self::post_modal(window, ModalDialogKind::ShortcutHelp);
    }

    menu::IDM_TOOLS_NOTIFICATIONS => {
        // The notification history (#1411, tools menu / command palette).
        //
        // **Post it instead of opening it here** (the same reason as #1725). `dispatch_commands!`
        // passes `&mut WindowState` to each handler, so running a dialog's modal loop inside it
        // would overlap the `&mut WindowState` that the re-entered `wnd_proc` creates from
        // `GWLP_USERDATA`. **Even if the rows are copied into values, the outer mutable reference
        // stays alive**, so copying does not close it. If it is posted, it opens after the
        // command's processing has finished = by then no borrow is alive.
        Self::post_modal(window, ModalDialogKind::NotificationHistory);
    }

    menu::IDM_TOOLS_OPERATION_LOG => {
        // The operation log (#1449, tools menu / command palette). The reason for posting instead
        // of opening is the same as `IDM_TOOLS_NOTIFICATIONS` just above (do not run a modal loop
        // inside a borrow).
        //
        // **The records are read on the writer thread, and posted after the reading has
        // finished.** Reading on the UI thread would stall the main window when the exe is on SMB
        // or the retained count is large. A completion that was queued just before is also written
        // before the read, so an operation that has just finished is included too.
        let target = window.0 as isize;
        crate::infrastructure::operation_log_repository::OperationLogWriter::global().snapshot_with(
            Box::new(move |entries| {
                post_app_message(
                    HWND(target as *mut _),
                    AppMessage::ShowModalDialog(ModalDialogKind::OperationLog { entries }),
                );
            }),
        );
    }

    menu::IDM_TOOLS_JOB_LIST => {
        // The job list (#2019, tools menu / command palette).
        //
        // **Post it instead of opening it here** (the same reason as `IDM_TOOLS_NOTIFICATIONS`
        // just above). The list is modeless, so merely opening it would not overlap a borrow, but
        // unless the route for opening is unified into one, a "side effect of creating a window"
        // would remain inside the `&mut WindowState` this arm holds. If it is posted, it opens
        // after the command's processing has finished.
        post_app_message(window, AppMessage::ShowJobList);
    }

    menu::IDM_HELP_ABOUT => {
        // About (#1183, menu only). The id definition, the menu bar placement and the command
        // registry entry existed but this was missing, so pressing it did nothing. The same
        // omission is guarded by `every_command_id_reaches_a_handler` (#1197).
        Self::post_modal(window, ModalDialogKind::About);
    }

    menu::IDM_VIEW_REFRESH => {
        let _ = NavigationController::refresh_active_pane(state, None);
    }

    menu::IDM_VIEW_AUTO_UPDATE => {
        // Toggles the pause of auto update (directory watching) (#1375). Re-establishing the
        // watch on pause / resume and re-importing on resume are handled on the controller side.
        use crate::presentation::windows::window_state::DirWatcherController;
        DirWatcherController::toggle_auto_update(state, window);
    }

    menu::IDM_WINDOW_CENTER => {
        // Move the window to the center of the primary monitor's work area (#1419). It is the same
        // pull-back destination as the automatic recovery at startup, and lets the user invoke by
        // hand the action "bring a lost window back to the usual place".
        crate::presentation::windows::main_window::placement::center_window_on_primary(window);
    }

    menu::IDM_OMNIBAR_SEARCH => {
        use crate::presentation::windows::window_state::OmnibarController;
        OmnibarController::activate_search(state, window);
    }

    menu::IDM_TOOLS_FIND_EMPTY_FOLDERS => {
        // Opens the empty folders under the current folder as search results (#941). The condition
        // is fixed, so it does not enter the Omnibar and navigates straight to
        // `search://...?empty=folders`.
        use crate::presentation::windows::window_state::OmnibarController;
        OmnibarController::search_empty_folders(state, window);
    }

    menu::IDM_VIEW_FLATTEN_SUBFOLDERS => {
        // Subfolder flattening toggle (#1424). Moves to `search://...?flatten=1`, which merges all
        // the items under the current folder into one list / returns to the original folder if the
        // flattened view is already shown.
        use crate::presentation::windows::window_state::OmnibarController;
        OmnibarController::toggle_flatten(state, window);
    }

    menu::IDM_VIEW_GRID => {
        // Toggles the active content pane between details ⇄ grid (large icons), and links the
        // thumbnail generation gate to it (#535).
        ViewSettingsController::toggle_content_view_mode(state);
    }

    menu::IDM_VIEW_ICON_SIZE_MEDIUM => {
        // Sets the grid icon size to medium (#883). If the details view is showing, it switches to
        // the grid.
        use crate::presentation::itemviews::item_list_view::IconSize;
        ViewSettingsController::set_icon_size(state, IconSize::Medium);
    }

    menu::IDM_VIEW_ICON_SIZE_LARGE => {
        use crate::presentation::itemviews::item_list_view::IconSize;
        ViewSettingsController::set_icon_size(state, IconSize::Large);
    }

    menu::IDM_VIEW_ICON_SIZE_EXTRA_LARGE => {
        use crate::presentation::itemviews::item_list_view::IconSize;
        ViewSettingsController::set_icon_size(state, IconSize::ExtraLarge);
    }

    menu::IDM_VIEW_SORT_NAME => {
        // Sorting from the keyboard / palette (#1480). A criterion command keeps the ascending /
        // descending order, and an order command keeps the criterion. Applying, persisting and the
        // background sort merge into the same `request_sort` as the column header.
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_sort_role(state, SortRole::Name);
    }

    menu::IDM_VIEW_SORT_SIZE => {
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_sort_role(state, SortRole::Size);
    }

    menu::IDM_VIEW_SORT_MODIFIED => {
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_sort_role(state, SortRole::ModifiedTime);
    }

    menu::IDM_VIEW_SORT_CREATED => {
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_sort_role(state, SortRole::CreatedTime);
    }

    menu::IDM_VIEW_SORT_TYPE => {
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_sort_role(state, SortRole::Type);
    }

    menu::IDM_VIEW_SORT_DATE_TAKEN => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_sort_role(state, SortRole::Metadata(MetadataField::DateTaken));
    }

    menu::IDM_VIEW_SORT_DIMENSIONS => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_sort_role(state, SortRole::Metadata(MetadataField::Dimensions));
    }

    menu::IDM_VIEW_SORT_TITLE => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_sort_role(state, SortRole::Metadata(MetadataField::Title));
    }

    menu::IDM_VIEW_SORT_ARTIST => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_sort_role(state, SortRole::Metadata(MetadataField::Artist));
    }

    menu::IDM_VIEW_SORT_ALBUM => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_sort_role(state, SortRole::Metadata(MetadataField::Album));
    }

    menu::IDM_VIEW_SORT_PAGES => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_sort_role(state, SortRole::Metadata(MetadataField::PageCount));
    }

    menu::IDM_VIEW_SORT_ASCENDING => {
        ViewSettingsController::set_sort_descending(state, false);
    }

    menu::IDM_VIEW_SORT_DESCENDING => {
        ViewSettingsController::set_sort_descending(state, true);
    }

    // Secondary key (#1462). The same `toggle_secondary_sort` as Ctrl+click on a column header.
    menu::IDM_VIEW_SORT_THEN_NAME => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Name,
        );
    }

    menu::IDM_VIEW_SORT_THEN_SIZE => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Size,
        );
    }

    menu::IDM_VIEW_SORT_THEN_MODIFIED => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::ModifiedTime,
        );
    }

    menu::IDM_VIEW_SORT_THEN_CREATED => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::CreatedTime,
        );
    }

    menu::IDM_VIEW_SORT_THEN_TYPE => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Type,
        );
    }

    menu::IDM_VIEW_SORT_THEN_DATE_TAKEN => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::DateTaken,
            ),
        );
    }

    menu::IDM_VIEW_SORT_THEN_DIMENSIONS => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Dimensions,
            ),
        );
    }

    menu::IDM_VIEW_SORT_THEN_TITLE => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Title,
            ),
        );
    }

    menu::IDM_VIEW_SORT_THEN_ARTIST => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Artist,
            ),
        );
    }

    menu::IDM_VIEW_SORT_THEN_ALBUM => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Album,
            ),
        );
    }

    menu::IDM_VIEW_SORT_THEN_PAGES => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::PageCount,
            ),
        );
    }

    menu::IDM_VIEW_SORT_CLEAR_SECONDARY => {
        ViewSettingsController::clear_secondary_sort(state);
    }

    menu::IDM_VIEW_SORT_NEXT_ROLE => {
        ViewSettingsController::cycle_sort_role(state, true);
    }

    menu::IDM_VIEW_SORT_PREV_ROLE => {
        ViewSettingsController::cycle_sort_role(state, false);
    }

    menu::IDM_VIEW_GROUP_NONE => {
        // Clears the group view (#880).
        ViewSettingsController::set_group_role(state, None);
    }

    menu::IDM_VIEW_GROUP_NAME => {
        // Groups by name (initial letter) (#880). The order inside a group stays as the current
        // sort.
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_group_role(state, Some(SortRole::Name));
    }

    menu::IDM_VIEW_GROUP_TYPE => {
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_group_role(state, Some(SortRole::Type));
    }

    menu::IDM_VIEW_GROUP_MODIFIED => {
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_group_role(state, Some(SortRole::ModifiedTime));
    }

    menu::IDM_VIEW_GROUP_CREATED => {
        // Groups by creation time (#1500). On an FS that does not supply it, all items become one
        // "Unknown" group.
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_group_role(state, Some(SortRole::CreatedTime));
    }

    menu::IDM_VIEW_GROUP_SIZE => {
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_group_role(state, Some(SortRole::Size));
    }

    menu::IDM_VIEW_GROUP_DATE_TAKEN => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_group_role(state, Some(SortRole::Metadata(MetadataField::DateTaken)));
    }

    menu::IDM_VIEW_GROUP_DIMENSIONS => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_group_role(state, Some(SortRole::Metadata(MetadataField::Dimensions)));
    }

    menu::IDM_VIEW_GROUP_TITLE => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_group_role(state, Some(SortRole::Metadata(MetadataField::Title)));
    }

    menu::IDM_VIEW_GROUP_ARTIST => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_group_role(state, Some(SortRole::Metadata(MetadataField::Artist)));
    }

    menu::IDM_VIEW_GROUP_ALBUM => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_group_role(state, Some(SortRole::Metadata(MetadataField::Album)));
    }

    menu::IDM_VIEW_GROUP_PAGES => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_group_role(state, Some(SortRole::Metadata(MetadataField::PageCount)));
    }

    menu::IDM_VIEW_SHOW_HIDDEN => {
        // Toggles showing hidden files, persists it per folder, and re-enumerates the current
        // folder (#835).
        ViewSettingsController::toggle_show_hidden(state);
    }

    menu::IDM_VIEW_SUSPEND_GLOBAL_HIDE => {
        // Toggles the temporary suspension of the always-hidden patterns (#1457), and re-fetches
        // all panes and the tree node of the current folder.
        ViewSettingsController::toggle_global_hide(state, window);
    }

    menu::IDM_VIEW_APPLY_VIEWPROPS => {
        // Recursively applies the current folder's view settings to all the subfolders under it
        // (#485).
        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;
        FileOperationController::apply_view_props_to_subtree(state, window);
    }

    menu::IDM_VIEW_RESET_VIEWPROPS => {
        // Discards the current folder's individual view settings and returns to the default
        // (#1492). It is applied by re-enumeration (showing hidden files changes the item set, so
        // it cannot be restored by writing back to the view).
        ViewSettingsController::reset_folder_view(state);
    }

    menu::IDM_VIEW_PREVIEW => {
        // Toggles the preview pane (#795). Host creation, layout and submitting the first
        // generation are consolidated in the controller.
        crate::presentation::windows::window_state::PreviewController::toggle(state, window);
    }

    menu::IDM_VIEW_INFO_PANE => {
        // Toggles the details pane (#1507). Opens and closes the same right dock as the preview,
        // with the Details tab.
        crate::presentation::windows::window_state::PreviewController::toggle_info_pane(
            state, window,
        );
    }

    menu::IDM_VIEW_PREVIEW_WINDOW => {
        // Switches the side pane between a separate window ⇄ the right dock (#1443).
        crate::presentation::windows::window_state::PreviewController::toggle_window(
            state, window,
        );
    }

    menu::IDM_VIEW_PREVIEW_WINDOW_TOPMOST => {
        // Switches whether the separate window is always on top (#1443).
        crate::presentation::windows::window_state::PreviewController::toggle_window_topmost(
            state,
        );
    }

    menu::IDM_VIEW_SWITCH_SIDE_PANE_TAB => {
        // Swaps only the tab of the side pane that is open (#2611). The same body as a click on the
        // tab bar.
        crate::presentation::windows::window_state::PreviewController::switch_tab(state, window);
    }

    menu::IDM_PREVIEW_ENCODING => {
        // Re-reads the text being previewed in another character encoding (#1361). Builds the
        // candidate popup from the contents at the time of pressing, and decodes the retained
        // bytes again with the chosen encoding.
        //
        // **Open it only after posting** (#1725). We are holding `&mut WindowState` here, and the
        // popup's modal loop would overlap that borrow.
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu(
                crate::presentation::windows::main_window::app_message::PopupMenuKind::PreviewEncoding,
            ),
        );
    }

    menu::IDM_VIEW_GROUP_MENU => {
        // The popup for the criterion of the group view (#2570). The chosen item merges into the
        // `IDM_VIEW_GROUP_*` arms above via `WM_COMMAND`. Open it only after posting (the same
        // reason as `IDM_VIEW_SORT_MENU`).
        post_app_message(window, AppMessage::ShowPopupMenu(PopupMenuKind::Group));
    }

    menu::IDM_FILTER_PRESET => {
        // Instant filter presets (#1356). The candidates are a built-in fixed table, so no value is
        // carried, and the opening side resolves the dates on the spot. **Open it only after
        // posting** (#1725) — we are holding `&mut WindowState` here, and the popup's modal loop
        // would overlap that borrow.
        post_app_message(window, AppMessage::ShowPopupMenu(PopupMenuKind::FilterPreset));
    }

    menu::IDM_VIEW_SORT_MENU => {
        // The popup for the sort criterion and the ascending / descending order (#1480). The chosen
        // item merges into the `IDM_VIEW_SORT_*` arms above via `WM_COMMAND`. **Open it only after
        // posting** (#1725, the same reason as `IDM_FILTER_PRESET`) — we are holding
        // `&mut WindowState` here, and the popup's modal loop would overlap that borrow.
        post_app_message(window, AppMessage::ShowPopupMenu(PopupMenuKind::Sort));
    }

    menu::IDM_SEARCH_SAVED_FILTER => {
        // Searches with a saved filter (#1451). The candidates depend on the settings, so the
        // opening side reads them and carries them by value. **Open it only after posting**
        // (#1725, the same reason as `IDM_FILTER_PRESET`).
        use crate::presentation::windows::window_state::saved_filter_menu::SavedFilterPurpose;
        post_app_message(
            window,
            AppMessage::ShowPopupMenu(PopupMenuKind::SavedFilter(SavedFilterPurpose::Search)),
        );
    }

    menu::IDM_FILTER_HOLD => {
        // Switches holding of the instant filter's matching word (#1347). No popup is opened, so
        // posting is not needed (the same reason as `IDM_PREVIEW_LOAD_FULL`).
        crate::presentation::windows::window_state::OmnibarController::toggle_held_filter(
            state, window,
        );
    }

    menu::IDM_FILTER_HOLD_SCOPE => {
        // Switches the setting for whether the held filter is also applied to operations (#2229).
        // No popup is opened, so posting is not needed (the same reason as `IDM_FILTER_HOLD`).
        // It is a no-op when `config_repository` is unset (tests) (the same convention as
        // `persist_view_mode_for_pane`).
        if let Some(repo) = &state.services.config_repository {
            let mut config = repo.load();
            let current = config.held_filter_scopes_operations();
            config
                .filter
                .get_or_insert_with(Default::default)
                .held_scopes_operations = Some(!current);
            let _ = repo.save(&config);
        }
        crate::presentation::windows::window_state::StatusUiController::update_status_info(state);
    }

    menu::IDM_PREVIEW_LOAD_FULL => {
        // Loads the rest of the preview body (#2002). Reading and decoding run on a worker, so this
        // only re-submits the request (no popup is opened, so posting is not needed).
        crate::presentation::windows::window_state::PreviewController::load_full_text(state);
    }

    menu::IDM_PREVIEW_LOAD_EXCLUDED => {
        // Loads a file that was stopped by the exclude patterns (#1471). Posting is not needed for
        // the same reason as `IDM_PREVIEW_LOAD_FULL`.
        crate::presentation::windows::window_state::PreviewController::load_excluded(state);
    }

    // Image preview operations (#1488). Changing the orientation affects only the display and does
    // not rewrite the contents of the file (when the selection moves, it returns to the original
    // orientation). When there is no target, the controller answers with a toast, so the arm only
    // calls `PreviewController::image_op` / `copy_image` (no popup is opened, so posting is not
    // needed. The same reason as `IDM_PREVIEW_LOAD_FULL`).
    menu::IDM_PREVIEW_ROTATE_LEFT => {
        crate::presentation::windows::window_state::PreviewController::image_op(
            state,
            crate::presentation::components::preview_host::ImageOp::RotateLeft,
        );
    }

    menu::IDM_PREVIEW_ROTATE_RIGHT => {
        crate::presentation::windows::window_state::PreviewController::image_op(
            state,
            crate::presentation::components::preview_host::ImageOp::RotateRight,
        );
    }

    menu::IDM_PREVIEW_FLIP_HORIZONTAL => {
        crate::presentation::windows::window_state::PreviewController::image_op(
            state,
            crate::presentation::components::preview_host::ImageOp::FlipHorizontal,
        );
    }

    menu::IDM_PREVIEW_FLIP_VERTICAL => {
        crate::presentation::windows::window_state::PreviewController::image_op(
            state,
            crate::presentation::components::preview_host::ImageOp::FlipVertical,
        );
    }

    menu::IDM_PREVIEW_ZOOM_ACTUAL => {
        crate::presentation::windows::window_state::PreviewController::image_op(
            state,
            crate::presentation::components::preview_host::ImageOp::ActualSize,
        );
    }

    menu::IDM_PREVIEW_ZOOM_FIT => {
        crate::presentation::windows::window_state::PreviewController::image_op(
            state,
            crate::presentation::components::preview_host::ImageOp::Fit,
        );
    }

    menu::IDM_PREVIEW_COPY_IMAGE => {
        crate::presentation::windows::window_state::PreviewController::copy_image(state, window);
    }

    menu::IDM_PREVIEW_COPY_TEXT => {
        crate::presentation::windows::window_state::PreviewController::copy_text(state, window);
    }

    // Preview advance (#1408). The real work is moving the list's cursor, and the preview follows
    // the cursor and switches. When there is no target (hidden, at an edge), the controller
    // answers with a toast, so the arm only calls it (no popup is opened, so posting is not
    // needed. The same reason as `IDM_PREVIEW_LOAD_FULL`).
    menu::IDM_PREVIEW_NEXT => {
        crate::presentation::windows::window_state::PreviewAdvanceController::advance(
            state,
            crate::presentation::windows::window_state::AdvanceDirection::Next,
        );
    }

    menu::IDM_PREVIEW_PREV => {
        crate::presentation::windows::window_state::PreviewAdvanceController::advance(
            state,
            crate::presentation::windows::window_state::AdvanceDirection::Prev,
        );
    }

    menu::IDM_PREVIEW_SLIDESHOW => {
        crate::presentation::windows::window_state::SlideshowController::toggle(state);
    }

    menu::IDM_ARCHIVE_ENCODING => {
        // Re-reads the file names of an archive in another code page (#1502). Builds the candidate
        // popup for the target at the time of pressing (the selected archive / the archive being
        // in), and applies the chosen code page to that archive only. The choice takes effect for
        // both the listing and the extraction at once. The reason for posting is the same as above
        // (#1725).
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu(
                crate::presentation::windows::main_window::app_message::PopupMenuKind::ArchiveEncoding,
            ),
        );
    }

    menu::IDM_ARCHIVE_PASSWORD => {
        // Explicitly deposits an archive password (#2177). The target at the time of pressing (the
        // selected archive / the archive being in) is decided here and then posted — a modal cannot
        // be opened while holding `&mut WindowState` (#1725 / #1942).
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::windows::window_state::ArchivePasswordController;
        use crate::presentation::windows::window_state::archive_password_controller::PasswordBlocked;

        match ArchivePasswordController::resolve_target(state) {
            Ok(archive) => {
                post_app_message(
                    window,
                    AppMessage::ShowModalDialog(ModalDialogKind::ArchivePasswordEntry { archive }),
                );
            }
            Err(blocked) => {
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::warning(match blocked {
                        PasswordBlocked::NoTarget => crate::fl!("toast-archive-password-no-target"),
                        PasswordBlocked::Unsupported => {
                            crate::fl!("toast-archive-password-unsupported")
                        }
                        PasswordBlocked::NotKeyable => {
                            crate::fl!("toast-archive-password-not-keyable")
                        }
                    }));
                }
            }
        }
    }

    // Visible columns of the details view (#836): each column item of the column header's
    // right-click menu. It toggles show / hide and persists it per folder to
    // `ViewProperties.visible_columns` (the #478 route). The Name column (`IDM_VIEW_COL_NAME`) is
    // mandatory, so it is listed as a disabled item and does not fire a command = the absence of
    // a branch here is intentional, and it is put in the allowlist of `tests.rs` with the reason
    // (#1197).
    menu::IDM_VIEW_COL_SIZE => {
        ViewSettingsController::toggle_column(state, crate::presentation::itemviews::columns::SIZE);
    }
    menu::IDM_VIEW_COL_TYPE => {
        ViewSettingsController::toggle_column(state, crate::presentation::itemviews::columns::TYPE);
    }
    menu::IDM_VIEW_COL_MODIFIED => {
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::MODIFIED,
        );
    }
    menu::IDM_VIEW_COL_CREATED => {
        // Creation time (#1500). The value can be taken synchronously from the enumeration result,
        // so no submission gate for resolution is needed.
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::CREATED,
        );
    }
    menu::IDM_VIEW_COL_STATUS => {
        // Cloud sync status (#1105). When turned on, resolution starts being submitted for the
        // visible range.
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::STATUS,
        );
    }
    menu::IDM_VIEW_COL_ZONE => {
        // The zone of Zone.Identifier (#1373). When turned on, resolution starts being submitted
        // for the visible range.
        ViewSettingsController::toggle_column(state, crate::presentation::itemviews::columns::ZONE);
    }
    menu::IDM_VIEW_COL_TAGS => {
        // File tags (#1317). The value is filled in synchronously by the decorator, so no
        // submission gate for resolution is needed.
        ViewSettingsController::toggle_column(state, crate::presentation::itemviews::columns::TAGS);
    }
    menu::IDM_VIEW_COL_DATE_TAKEN => {
        // Item metadata (#1385). When turned on, resolution starts being submitted for the visible
        // range (common to the 6 columns).
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::DATE_TAKEN,
        );
    }
    menu::IDM_VIEW_COL_DIMENSIONS => {
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::DIMENSIONS,
        );
    }
    menu::IDM_VIEW_COL_TITLE => {
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::TITLE,
        );
    }
    menu::IDM_VIEW_COL_ARTIST => {
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::ARTIST,
        );
    }
    menu::IDM_VIEW_COL_ALBUM => {
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::ALBUM,
        );
    }
    menu::IDM_VIEW_COL_PAGES => {
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::PAGES,
        );
    }

    menu::IDM_VIEW_TREE => {
        state.ui.layout_state.show_tree_view = !state.ui.layout_state.show_tree_view;
        use crate::presentation::windows::main_window_layout::MainWindowLayout;
        unsafe {
            let mut rect = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
            MainWindowLayout::layout(window, state, rect.right - rect.left, rect.bottom - rect.top);
        }
        if state.ui.layout_state.show_tree_view {
            // Tree display ON: forcibly sync to the current path even if the URL is the same.
            PanelHost::reload(state, window);
        } else {
            // Fold away the filter of the tree that disappears (#1447).
            crate::presentation::windows::window_state::OmnibarController::dismiss_tree_filter_for_hidden_tree(
                state, window,
            );
            // Also release the tree selection lock (#1898).
            crate::presentation::windows::window_state::TreeController::release_lock_without_realign(
                state,
            );
            state.ui.layout_state.last_focused_pane =
                crate::presentation::windows::window_state::FocusedPane::ListView;
            LayoutController::restore_active_pane_focus(state);
        }
    }

    menu::IDM_TREE_REVEAL_CURRENT => {
        // Re-aligns the tree to the current location (#1752). It calls the controller directly
        // rather than `PanelHost::reload` — the latter re-runs every panel such as the preview, so
        // it is too broad for this operation that wants to align only the tree. **It is not the
        // following-purpose `sync_tree_with_current_path`** — that one does not open section
        // headings, so calling it right after "collapse all" does nothing on the screen
        // (confirmed on a real machine).
        use crate::presentation::windows::window_state::TreeController;
        TreeController::reveal_current_path(state, window);
    }

    menu::IDM_TREE_COLLAPSE_ALL => {
        // Folds the whole tree (#1752). The folding of section headings is picked up by
        // `collect_collapsed_sections` at save time, so there is no need to touch the config here.
        use crate::presentation::windows::window_state::TreeController;
        TreeController::collapse_all_nodes(state, window);
    }

    menu::IDM_TREE_COLLAPSE_OTHERS => {
        // Folds all branches except the one leading to the current location (#1468). The
        // controller side holds the composition "fold everything → reopen down to the current
        // location" (calling the 2 commands in sequence here would run the cleanup twice).
        use crate::presentation::windows::window_state::TreeController;
        TreeController::collapse_to_current_path(state, window);
    }

    menu::IDM_TREE_FILTER => {
        // Enters the tree filter input (#1447). The same mode as `/` when the tree has the focus.
        // It filters the tree regardless of where the command came from (menu, palette), so it
        // enters directly without going through the focus dispatch (`activate_for_focus`).
        use crate::presentation::windows::window_state::OmnibarController;
        OmnibarController::activate_tree_filter(state, window);
    }

    menu::IDM_TREE_LOCK => {
        // Toggles the tree selection lock (#1898). The controller handles the toast and the status
        // update.
        use crate::presentation::windows::window_state::TreeController;
        TreeController::toggle_lock(state, window);
    }

    // Switching the display of the toolbar / status bar (#1505). It only flips the state and
    // hands it to `apply_bar_visibility` — everything that follows the change of a band's height
    // (the Mica extension amount, the toast's bottom margin, the layout) is held there.
    menu::IDM_VIEW_TOOLBAR => {
        state.ui.layout_state.show_toolbar = !state.ui.layout_state.show_toolbar;
        if !state.ui.layout_state.show_toolbar {
            // If the focus was on the band before hiding, return it to the content instead of
            // leaving it on an invisible window. It also leaves `TabCycle`, so left as it is the
            // user could no longer escape with Tab.
            Self::rescue_focus_from_hidden_bar(state, HiddenBar::Toolbar);
        }
        LayoutController::apply_bar_visibility(state, window);
    }
    // Folder bar (#1431). The same form as the toolbar.
    menu::IDM_VIEW_FOLDER_BAR => {
        let show = !state.ui.layout_state.show_folder_bar;
        state.ui.layout_state.show_folder_bar = show;
        if !show {
            Self::rescue_focus_from_hidden_bar(state, HiddenBar::FolderBar);
        }
        // Save just this one key on the spot. The "Bookmarks" panel of the settings dialog sets
        // its checkbox from the value on disk and writes it back unconditionally on OK
        // (`on_settings_changed` flows it to all windows). Without saving, if the user shows the
        // bar from the menu and then changes only another panel and presses OK, the bar disappears
        // with the stale value from when the dialog was opened (the self-review of #1431).
        if let Some(repo) = &state.services.config_repository {
            let mut config = repo.load();
            if config.window.show_folder_bar != show {
                config.window.show_folder_bar = show;
                if let Err(e) = repo.save(&config) {
                    log::warn!("Failed to save the display state of the folder bar: {e:?}");
                }
            }
        }
        LayoutController::apply_bar_visibility(state, window);
    }
    menu::IDM_VIEW_STATUS_BAR => {
        state.ui.layout_state.show_status_bar = !state.ui.layout_state.show_status_bar;
        LayoutController::apply_bar_visibility(state, window);
    }

    menu::IDM_NAV_UP => {
        // Move to the parent folder. It used to synthesize a KeyEvent{VK_BACK} and send it back to
        // the keyboard's handle_navigation, but now it calls the controller directly (synthesis
        // removed, #878).
        let active_idx = state.ui.pane_manager.active_pane_index();
        NavigationController::navigate_go_up(state, window, active_idx);
    }

    // ===== View mode / Omnibar (#878 keyboard bindings) =====
    menu::IDM_VIEW_SINGLE_PANE => {
        LayoutController::set_pane_mode(state, window, false);
    }
    menu::IDM_VIEW_DUAL_PANE => {
        LayoutController::set_pane_mode(state, window, true);
    }
    menu::IDM_OMNIBAR_EDIT => {
        // Focus the address bar. By default the breadcrumb is visible, so first switch to edit
        // mode to bring out the COMBOBOX (#676). The focus and select-all are done by
        // activate_edit.
        crate::presentation::windows::window_state::OmnibarController::activate_edit(state, window);
    }
}

impl ViewHandler {
    /// Posts a request for a modal dialog (#1940).
    ///
    /// The arms of `dispatch_commands!` hold `&mut WindowState`, so a dialog must not be opened
    /// here. If it is posted, it opens after the command's processing has finished = by then no
    /// borrow is alive.
    fn post_modal(window: HWND, kind: ModalDialogKind) {
        post_app_message(window, AppMessage::ShowModalDialog(kind));
    }

    /// Opens the settings dialog (the delivery destination of [`ModalDialogKind::Settings`]).
    ///
    /// The borrow has 3 segments (the same form as `popup_host`):
    /// 1. **Before opening** — take the `Arc`s of the repository, the folder manager and migemo,
    ///    and the font **by value**.
    /// 2. **During the modal loop** — zero borrows.
    /// 3. **After closing** — do nothing (applying the settings is done by `SettingsDialog`
    ///    itself via saving).
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    pub unsafe fn open_settings(window: HWND) {
        // Segment 1.
        let Some((repo, folders, migemo, ui_font)) = (unsafe { popup_host::state_of(window) })
            .and_then(|state| {
                let repo = state.services.config_repository.clone()?;
                Some((
                    repo,
                    state.services.registered_folder_manager.clone(),
                    state.ui.migemo.clone(),
                    state.ui.theme_state.ui_font.unwrap_or_default(),
                ))
            })
        else {
            return;
        };
        // Segment 2.
        let _ = SettingsDialog::new(window, repo, folders, migemo).show(ui_font);
    }

    /// Exports the whole set of settings (the delivery destination of
    /// [`ModalDialogKind::SettingsExport`], #1957).
    ///
    /// No borrow segment is needed at all — `run_export` looks only at the `HWND`.
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    pub unsafe fn open_settings_export(window: HWND) {
        crate::presentation::dialogs::settings_transfer::run_export(window);
    }

    /// Imports the whole set of settings (the delivery destination of
    /// [`ModalDialogKind::SettingsImport`], #1957).
    ///
    /// Applying ([`AppMessage::SettingsImported`]) is posted after the import has finished (see
    /// the doc of `settings_transfer::run_import`). **The post here happens after the modal has
    /// closed**, so no borrow is alive.
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    pub unsafe fn open_settings_import(window: HWND) {
        if crate::presentation::dialogs::settings_transfer::run_import(window) {
            // To all windows (#798. The same reason as `SettingsChanged`).
            crate::presentation::windows::window_registry::broadcast(|| {
                AppMessage::SettingsImported
            });
        }
    }

    /// Opens the shortcut list (the delivery destination of [`ModalDialogKind::ShortcutHelp`]).
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    pub unsafe fn open_shortcut_help(window: HWND) {
        use crate::presentation::dialogs::shortcut_help_dialog::ShortcutHelpDialog;

        let Some(ui_font) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.ui.theme_state.ui_font.unwrap_or_default())
        else {
            return;
        };
        if let Err(e) = ShortcutHelpDialog::new(window).show(ui_font) {
            log::error!("Failed to show the shortcut list dialog: {e}");
        }
    }

    /// Opens About (the delivery destination of [`ModalDialogKind::About`]).
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    pub unsafe fn open_about(window: HWND) {
        use crate::presentation::dialogs::about_dialog::AboutDialog;

        let Some(ui_font) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.ui.theme_state.ui_font.unwrap_or_default())
        else {
            return;
        };
        if let Err(e) = AboutDialog::new(window).show(ui_font) {
            log::error!("Failed to show the About dialog: {e}");
        }
    }

    /// When hiding the toolbar (or the folder bar), returns the focus that was on the band to the
    /// content (#1505 / #1431).
    ///
    /// The command bar is a self-drawn single window with `WS_TABSTOP`. Even after
    /// `ShowWindow(SW_HIDE)` the focus does not move automatically, and the invisible window keeps
    /// receiving key input (it has left `TabCycle`, so `Tab` cannot get out either). When hiding
    /// from the palette or `[keybindings]`, the focus is normally not on the band, so it is
    /// returned **only when it is on it**.
    ///
    /// **The windows it looks at are the same set as the windows it hides**
    /// ([`hidden_bar_windows`]). The DriveBar is a sibling of the band and calls `SetFocus` on
    /// itself when clicked (`drive_bar/event_handler.rs`), so checking only the band body would
    /// miss the rescue when "hiding after touching the DriveBar" (pointed out in review). By not
    /// writing the 2 sets separately, the accident of only one of them growing is eliminated.
    ///
    /// The folder bar (#1431) needs the same rescue for the same reason. However, **only the
    /// windows of the bar being hidden are checked** (`hidden`) — the focus is not taken away when
    /// it is on the bar that remains displayed.
    fn rescue_focus_from_hidden_bar(state: &WindowState, hidden: HiddenBar) {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;

        let focus = unsafe { GetFocus() };
        if focus.is_invalid() {
            // This thread has no focus (another application is in front). There is nowhere to
            // return it to either.
            return;
        }
        if hidden_bar_windows(state, hidden).contains(&Some(focus)) {
            LayoutController::restore_active_pane_focus(state);
        }
    }
}

/// The bar that is hidden by switching the display (the target of the check in
/// [`ViewHandler::rescue_focus_from_hidden_bar`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HiddenBar {
    /// The command bar (and its sibling, the DriveBar).
    Toolbar,
    /// The folder bar (#1431).
    FolderBar,
}

/// The windows of the bar being hidden. For the toolbar, [`MainWindowLayout::band_windows`] (the
/// same set as the windows to hide).
///
/// [`MainWindowLayout::band_windows`]: crate::presentation::windows::main_window_layout::MainWindowLayout::band_windows
fn hidden_bar_windows(state: &WindowState, hidden: HiddenBar) -> Vec<Option<HWND>> {
    use crate::presentation::windows::main_window_layout::MainWindowLayout;
    match hidden {
        HiddenBar::Toolbar => state
            .ui
            .ui_components
            .toolbar
            .as_ref()
            .map(|tb| MainWindowLayout::band_windows(tb.as_ref()).to_vec())
            .unwrap_or_default(),
        HiddenBar::FolderBar => vec![
            state
                .ui
                .ui_components
                .folder_bar
                .as_ref()
                .map(|fb| fb.get_handle()),
        ],
    }
}
