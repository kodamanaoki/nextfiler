pub const APP_NAME: &str = "NextFiler";

pub mod layout {
    pub const TOP_MARGIN: i32 = 2;
    pub const SIDE_MARGIN: i32 = 2;
    pub const ADDRESS_BAR_HEIGHT: i32 = 32;
    pub const BRIDGE_MARGIN: i32 = 6;
    pub const TOOLBAR_HEIGHT: i32 = 38;
    pub const BOTTOM_MARGIN: i32 = 6;
    pub const STATUS_BAR_HEIGHT: i32 = 30;
    pub const TAB_CONTROL_HEIGHT: i32 = 30;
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
    /// 即時フィルタ入力欄（#642）。アドレスバー行に重ねて表示する EDIT。
    pub const FILTER_INPUT: i32 = 9;

    // Dialog Controls (Common)
    pub const ID_OK: i32 = 1;
    pub const ID_CANCEL: i32 = 2;

    // Property Dialog Specific
    pub const PROP_READONLY: isize = 101;
    pub const PROP_HIDDEN: isize = 102;
    pub const PROP_SYSTEM: isize = 103;
    pub const PROP_ARCHIVE: isize = 104;
}

pub mod msg {
    // Message ID Offsets from WM_APP
    pub const WM_APP_OFFSET_KEY_EVENT: u32 = 1;
    pub const WM_APP_OFFSET_SYNC_TREE: u32 = 2;
    pub const WM_APP_OFFSET_FILE_OP_COMPLETE: u32 = 3;
    pub const WM_APP_OFFSET_CLOSE_TAB: u32 = 4;
    pub const WM_APP_OFFSET_FILE_OP_PROGRESS: u32 = 5;
    pub const WM_APP_OFFSET_FILE_OP_CANCEL: u32 = 6;
    pub const WM_APP_OFFSET_SP_LOGIN_SUCCESS: u32 = 7;
    pub const WM_APP_OFFSET_SP_LOGIN_ERROR: u32 = 8;
    pub const WM_APP_OFFSET_TOKEN_REFRESHED: u32 = 9;
    pub const WM_APP_OFFSET_TOKEN_REFRESH_FAILED: u32 = 10;
    pub const WM_APP_OFFSET_ODB_LOGIN_SUCCESS: u32 = 11;
    pub const WM_APP_OFFSET_ODB_LOGIN_ERROR: u32 = 12;
    pub const WM_APP_OFFSET_ODP_LOGIN_SUCCESS: u32 = 13;
    pub const WM_APP_OFFSET_ODP_LOGIN_ERROR: u32 = 14;
    pub const WM_APP_OFFSET_ODB_TOKEN_REFRESHED: u32 = 15;
    pub const WM_APP_OFFSET_ODB_TOKEN_REFRESH_FAILED: u32 = 16;
    pub const WM_APP_OFFSET_ODP_TOKEN_REFRESHED: u32 = 17;
    pub const WM_APP_OFFSET_ODP_TOKEN_REFRESH_FAILED: u32 = 18;
    pub const WM_APP_OFFSET_TAB_SELECTED: u32 = 19;
    pub const WM_APP_OFFSET_GD_LOGIN_SUCCESS: u32 = 24;
    pub const WM_APP_OFFSET_GD_LOGIN_ERROR: u32 = 25;
    pub const WM_APP_OFFSET_GD_TOKEN_REFRESHED: u32 = 26;
    pub const WM_APP_OFFSET_GD_TOKEN_REFRESH_FAILED: u32 = 27;
    pub const WM_APP_OFFSET_DROPBOX_LOGIN_SUCCESS: u32 = 28;
    pub const WM_APP_OFFSET_DROPBOX_LOGIN_ERROR: u32 = 29;
    pub const WM_APP_OFFSET_DROPBOX_TOKEN_REFRESHED: u32 = 30;
    pub const WM_APP_OFFSET_DROPBOX_TOKEN_REFRESH_FAILED: u32 = 31;
    pub const WM_APP_OFFSET_APPLY_THEME: u32 = 20;
    pub const WM_APP_OFFSET_AUTH_DIALOG_CLOSED: u32 = 21;
    pub const WM_APP_OFFSET_SETTINGS_CHANGED: u32 = 23;
    pub const WM_APP_OFFSET_LIST_DIR_COMPLETE: u32 = 32;
    pub const WM_APP_OFFSET_TREE_EXPAND_COMPLETE: u32 = 33;
    /// 可視範囲ロール解決ジョブ（アイコン等）の完了通知。
    pub const WM_APP_OFFSET_ROLE_RESOLVED: u32 = 34;
    /// TreeView スクロール/ホイールで可視範囲が変化したことの通知。
    /// 受信側は可視 HTREEITEM 集合に対してロール解決ジョブを再投入する。
    pub const WM_APP_OFFSET_TV_VIEWPORT_CHANGED: u32 = 35;
    /// ローカルフォルダーの外部変更を `DirectoryWatcher` が検知したことの通知 (#536)。
    /// `WPARAM` に対象ペイン index を載せ、受信側は該当ペインをフル再列挙する。
    pub const WM_APP_OFFSET_FS_CHANGED: u32 = 36;
    /// ツリービューの再帰監視 (#537) が外部変更を検知したことの通知。受信側は監視サービスが
    /// 蓄積した「変更された親ディレクトリ」集合をドレインし、該当ツリーノードを再取得する。
    pub const WM_APP_OFFSET_TREE_FS_CHANGED: u32 = 37;
    /// ディレクトリ列挙ジョブの部分バッチ通知 (#533)。巨大ディレクトリのスキャン途中で
    /// 到着したバッチを逐次表示するために使う。ペイロードは `Box<ListDirPartial>` のポインタ。
    pub const WM_APP_OFFSET_LIST_DIR_PARTIAL: u32 = 38;
    /// 非ローカル→外部アプリへの move 完了後の元削除要求 (#597)。`IDataObjectAsyncCapability`
    /// の非同期転送完了（`EndOperation`）がワーカースレッドから投函し、UI スレッドで元削除を
    /// `submit_delete`（FS-aware・Undo 連携）へ流す。ペイロードは `Box<VirtualMoveDeletePayload>`。
    pub const WM_APP_OFFSET_VIRTUAL_MOVE_DELETE: u32 = 39;
    /// 列ヘッダー再ソートの背景ジョブ（#540 Phase 2b 経路B）の完了通知。Concurrent レーンの
    /// `SortJob` が算出した新しい表示順を UI スレッドへ運ぶ。ペイロードは `Box<SortDoneCompletion>`。
    pub const WM_APP_OFFSET_SORT_DONE: u32 = 40;
    pub const WM_APP_OFFSET_BOX_LOGIN_SUCCESS: u32 = 41;
    pub const WM_APP_OFFSET_BOX_LOGIN_ERROR: u32 = 42;
    pub const WM_APP_OFFSET_BOX_TOKEN_REFRESHED: u32 = 43;
    pub const WM_APP_OFFSET_BOX_TOKEN_REFRESH_FAILED: u32 = 44;
}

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
