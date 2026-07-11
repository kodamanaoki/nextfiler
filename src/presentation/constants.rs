pub const APP_NAME: &str = "NextFiler";

pub mod layout {
    // 4px グリッド整列（#673）。TOP/SIDE_MARGIN=2 は面の外周ヘアラインのため据え置き。
    pub const TOP_MARGIN: i32 = 2;
    pub const SIDE_MARGIN: i32 = 2;
    pub const ADDRESS_BAR_HEIGHT: i32 = 32;
    pub const BRIDGE_MARGIN: i32 = 8;
    pub const TOOLBAR_HEIGHT: i32 = 40;
    pub const BOTTOM_MARGIN: i32 = 8;
    pub const STATUS_BAR_HEIGHT: i32 = 32;
    pub const TAB_CONTROL_HEIGHT: i32 = 32;
    pub const SPLITTER_HIT_TEST_TOLERANCE: i32 = 5;

    pub const MIN_WINDOW_WIDTH: i32 = 640;
    pub const MIN_WINDOW_HEIGHT: i32 = 480;

    // Tab Close Button
    pub const TAB_CLOSE_BUTTON_SIZE: i32 = 16;
    pub const TAB_CLOSE_BUTTON_MARGIN: i32 = 2;

    // Tab Corner
    pub const TAB_CORNER_RADIUS: i32 = 4;

    // Tab Layout
    pub const TAB_MIN_WIDTH: i32 = 60;
    pub const TAB_LEFT_PADDING: i32 = 8;
    pub const TAB_RIGHT_PADDING: i32 = 4;
    pub const TAB_ICON_SIZE: i32 = 16;
    pub const TAB_ICON_GAP: i32 = 4;
    pub const TAB_CLOSE_GAP: i32 = 4;

    // Tree View
    pub const MAX_PATH_BUFFER_SIZE: usize = windows::Win32::Foundation::MAX_PATH as usize;
}

pub mod id {
    // Main Window Controls
    pub const ADDRESS_BAR: i32 = 1;
    pub const DRIVE_BAR: i32 = 2;
    pub const STATUS_BAR: i32 = 3;
    pub const TREE_VIEW: i32 = 4;
    pub const LIST_VIEW: i32 = 5;
    pub const LIST_VIEW_2: i32 = 6;
    pub const TAB_CONTROL_1: i32 = 7;
    pub const TAB_CONTROL_2: i32 = 8;

    // Dialog Controls (Common)
    pub const ID_OK: i32 = 1;
    pub const ID_CANCEL: i32 = 2;

    // Property Dialog Specific
    pub const PROP_READONLY: isize = 101;
    pub const PROP_HIDDEN: isize = 102;
    pub const PROP_SYSTEM: isize = 103;
    pub const PROP_ARCHIVE: isize = 104;
}

// WM_APP カスタムメッセージのオフセット定数群は #685 で全廃した。全メッセージは
// `presentation::windows::main_window::app_message` の `AppMessage` enum + 単一 `WM_APP_DISPATCH`
// へ集約され、値の組み立ては同モジュールに一元化されている。

pub mod file_op {
    // JobManager の worker_loop が PostMessageW で送る操作種別
    pub const CREATE_DIR: usize = 1;
    pub const CREATE_FILE: usize = 2;
    pub const RENAME: usize = 4;
    pub const CHANGE_ATTRIBUTES: usize = 5;
    pub const DELETE_ITEMS: usize = 6;
    pub const COPY_ITEMS: usize = 7;
    pub const MOVE_ITEMS: usize = 8;
    pub const DUPLICATE_ITEM: usize = 9;
    pub const COMPRESS_ITEMS: usize = 10;
    pub const EXTRACT_ITEMS: usize = 11;
    pub const UPDATE_TIMESTAMPS: usize = 12;
    // list view のディレクトリ列挙ジョブ（Concurrent レーン）
    pub const LIST_DIR: usize = 13;
    // tree view の子要素展開ジョブ（Concurrent レーン）
    pub const TREE_EXPAND: usize = 14;
    // 可視範囲ロール解決ジョブ（Concurrent レーン）
    pub const ROLE_RESOLVE: usize = 15;
    // ごみ箱からの復元ジョブ（Undo の delete 逆操作。#541）
    pub const RESTORE_ITEMS: usize = 16;
    // ショートカット（.lnk）作成ジョブ（右ドラッグ／Ctrl+Shift D&D。#590）
    pub const CREATE_SHORTCUTS: usize = 17;
    // 列ヘッダー再ソートの背景ジョブ（#540 Phase 2b 経路B。Concurrent レーン）
    pub const SORT: usize = 18;
}

pub mod time {
    use std::time::Duration;

    pub const SEARCH_INPUT_TIMEOUT: Duration = Duration::from_secs(1);
    pub const SEARCH_RESET_TIMEOUT: Duration = Duration::from_secs(3);

    // トークンリフレッシュ間隔: 5分 (SharePoint有効期限60分に対して)
    pub const TOKEN_REFRESH_INTERVAL: Duration = Duration::from_secs(300);
}

pub mod timer {
    pub const SEARCH_TIMER_ID: usize = 1;
    pub const TOKEN_REFRESH_TIMER_ID: usize = 2;
    pub const ONEDRIVE_BUSINESS_TOKEN_REFRESH_TIMER_ID: usize = 3;
    pub const ONEDRIVE_PERSONAL_TOKEN_REFRESH_TIMER_ID: usize = 4;
    pub const GOOGLE_DRIVE_TOKEN_REFRESH_TIMER_ID: usize = 5;
    pub const DROPBOX_TOKEN_REFRESH_TIMER_ID: usize = 6;
    /// 表示中ローカルフォルダーの存在確認 (#552)。親より上の階層の外部削除は監視で検知
    /// できないため、定期的に存在を確認し、消えていれば最寄りの祖先へフォールバックする。
    pub const FOLDER_EXISTENCE_TIMER_ID: usize = 7;
    pub const BOX_TOKEN_REFRESH_TIMER_ID: usize = 8;
}

pub mod shell {
    pub const GUID_THIS_PC: &str = "shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
}
