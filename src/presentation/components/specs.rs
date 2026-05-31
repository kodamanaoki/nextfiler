use crate::application::item_model::ItemModel;
use crate::application::roles_updater::ViewportRange;
use crate::presentation::theme::Theme;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::HICON;

/// ListView 操作の抽象インターフェース（プレゼンテーション層のポート）。
///
/// アプリ層（pane_controller / command_handler / keyboard 等）はこのトレイト越しに
/// リストビューを駆動する。本番実装はオーナードロー統一ビュー
/// [`ItemListView`](crate::presentation::itemviews::item_list_view::ItemListView)。
/// データは行単位の `add_item` ではなく [`ItemModel`] を `set_model` で渡す（#480）。
///
/// 選択の二系統語彙: ハイライト選択／フォーカス（`set_selected_item` /
/// `get_selected_item_index(es)` / `get_focused_item_index` / `remove_selection_and_focus` /
/// `clear_all_selection_and_focus`）と、ファイル操作の対象となるチェック集合
/// （`is_selected` ＝チェック判定 / `toggle_selection` / `select_all` / `has_any_checked`）。
pub trait ListViewOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn resize(&self, x: i32, y: i32, width: i32, height: i32);
    fn set_visible(&self, visible: bool);
    fn set_columns(&self, theme: &Theme);
    fn update_column_headers(&self, theme: &Theme);
    /// 表示するモデルを差し替える（一覧の反映）。ビューがモデルを所有する。
    fn set_model(&self, model: Box<dyn ItemModel>);
    /// 非同期に解決された実アイコンを 1 行へ反映する（`WM_APP_ROLE_RESOLVED` 受信時）。
    fn apply_resolved_icon(&self, index: usize, icon: i32);
    /// 現在の可視範囲（ロール解決の viewport 起動に使う）。
    fn viewport_range(&self) -> ViewportRange {
        ViewportRange::default()
    }
    fn get_selected_item_index(&self) -> Option<i32>;
    fn get_selected_item_indices(&self) -> Vec<i32>;
    fn get_focused_item_index(&self) -> Option<i32>;
    fn ensure_visible(&self, index: i32);
    fn set_selected_item(&self, index: i32);
    fn get_item_count(&self) -> i32;
    fn is_selected(&self, index: i32) -> bool;
    fn toggle_selection(&self, index: i32);
    fn select_all(&self, select: bool);
    fn remove_selection_and_focus(&self, index: i32);
    fn has_any_checked(&self) -> bool;
    fn clear_all_selection_and_focus(&self);
    fn apply_theme(&self, theme: &Theme, font: HFONT);
}

/// TabControl操作の抽象インターフェース
pub trait TabControlOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn resize(&self, x: i32, y: i32, width: i32, height: i32);
    /// タブを挿入する。`icon` が `Some` の場合はアイコンを表示する。
    /// `icon` の所有権はこのメソッドに移り、内部で `DestroyIcon` が呼ばれる。
    fn insert_tab(&mut self, index: usize, text: &str, icon: Option<HICON>);
    fn delete_tab(&mut self, index: usize);
    fn set_item_text(&mut self, index: usize, text: &str);
    /// タブのアイコンを更新する。将来のフォルダ固有アイコン表示向け拡張ポイント。
    /// `icon` の所有権はこのメソッドに移り、内部で `DestroyIcon` が呼ばれる。
    fn set_tab_icon(&mut self, tab_index: usize, icon: HICON);
    fn get_current_sel(&self) -> Option<usize>;
    fn set_current_sel(&mut self, index: usize);
    fn apply_theme(&mut self, theme: &Theme, font: HFONT);
    fn set_dpi(&mut self, dpi: u32);
    fn hit_test(&self, pt: POINT) -> Option<usize>;
}

/// TreeView操作の抽象インターフェース
pub trait TreeViewOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn resize(&self, x: i32, y: i32, width: i32, height: i32);
    fn set_visible(&self, visible: bool);
    fn insert_item(
        &self,
        text: &str,
        parent: Option<isize>,
        param: isize,
        icon_index: i32,
    ) -> isize;
    fn delete_all_items(&self);
    fn delete_item(&self, h_item: isize);
    fn delete_children(&self, h_item: isize);
    fn expand(&self, h_item: isize);
    fn get_selected_item(&self) -> isize;
    fn get_child(&self, h_item: isize) -> isize;
    fn get_item_text(&self, h_item: isize) -> String;
    fn select_item(&self, h_item: isize);
    fn apply_theme(&self, theme: &Theme, font: HFONT);
}

/// AddressBar操作の抽象インターフェース
pub trait AddressBarOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn set_path(&self, path: &str);
    fn get_path(&self) -> String;
    fn get_selected_history(&self) -> Option<String>;
    fn resize(&self, x: i32, y: i32, width: i32, height: i32);
    fn add_history(&self, path: &str);
    /// 表示テキスト（display）とナビゲーション値（nav）を分けて履歴に追加する。
    /// display はドロップダウンに表示する文字列、nav は from_string() でパース可能な文字列。
    /// デフォルト実装は nav のみを使う（後方互換）。
    fn add_history_display(&self, display: &str, nav: &str) {
        let _ = display;
        self.add_history(nav);
    }
    fn select_all(&self);
    fn apply_font(&self, font: HFONT);
    fn set_item_height(&self, index: i32, height: i32);
    fn delete_word_backwards(&self);
}

/// DateTimePicker操作の抽象インターフェース
pub trait DateTimePickerOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn resize(&self, x: i32, y: i32, width: i32, height: i32);
    fn set_format(&self, format: &str);
    fn set_system_time(&self, st: windows::Win32::Foundation::SYSTEMTIME);
    fn get_system_time(&self) -> Option<windows::Win32::Foundation::SYSTEMTIME>;
    fn apply_font(&self, font: HFONT);
}

/// DriveBar操作の抽象インターフェース
pub trait DriveBarOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn resize(&self, x: i32, y: i32, width: i32, height: i32);
    fn add_drive(&self, drive: &str);
    fn get_selected_drive(&self) -> Option<String>;
    fn select_drive_from_path(&self, path: &str);
    fn set_cur_sel(&self, index: usize);
    fn set_item_height(&self, index: i32, height: i32);
    fn apply_font(&self, font: HFONT);
}

/// StatusBar操作の抽象インターフェース
pub trait StatusBarOperation {
    fn get_handle(&self) -> HWND;
    fn set_parts(&self, widths: &[i32]);
    fn set_part_text(&self, part: usize, text: &str);
    fn set_text(&self, text: &str);
    fn resize(&self, width: i32, height: i32, y: i32);
    fn apply_font(&self, font: HFONT);
}

/// Toolbar操作の抽象インターフェース
pub trait ToolbarOperation {
    fn get_buttons(&self) -> &[(HWND, i32)];
    fn get_drive_bar(&self) -> Option<&dyn DriveBarOperation>;
    fn resize(&mut self, x: i32, y: i32, width: i32, height: i32);
    fn set_font(&self, font: HFONT);
    fn update_icons(&mut self, dpi: u32);
}
