//! オーナードロー統一ビュー（Dolphin `kitemviews/` 相当）の幾何・描画基盤。
//!
//! データ層（`ItemModel`）はビュー非依存のため `application` に置くが、
//! 本モジュールはピクセル幾何や Win32 描画に関わる presentation 層の部品を集約する。

pub mod clipboard;
pub mod columns;
pub mod controller;
pub mod drag_source;
pub mod drop_description;
pub mod external_drop_target;
pub mod file_colors;
pub mod item_list_view;
pub mod layouter;
pub mod overlay_badges;
pub mod selection_manager;
pub mod shell_binding;
pub mod shell_context_menu;
pub mod tag_badges;
pub mod thumbnail_cache;
pub mod virtual_data_object;
