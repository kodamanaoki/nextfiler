//! Geometry and drawing foundation of the unified owner-draw view (the counterpart of Dolphin's
//! `kitemviews/`).
//!
//! The data layer (`ItemModel`) is view-independent and therefore lives in `application`;
//! this module gathers the presentation-layer parts that deal with pixel geometry and Win32
//! drawing.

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
