//! The pseudo file system for "Home" (`home://`) (#681).
//!
//! The pseudo root that "Home" points to, at the top of a new tab / the tree. It is the place that
//! shows a **card-style home screen** (drives / pinned / recent files), the counterpart of
//! Explorer's "Home" and Files' "Home", and it is listed in the
//! [`scheme_registry`](crate::application::navigator::scheme_registry) as a section pseudo root of
//! the same kind as `drives://` / `cloud://` / `pinned://` from #656. As a result the address bar,
//! tabs, history, argv and jump-list checks keep working through the existing routes.
//!
//! **It has no direct children** ([`build_home_children`] is always empty). The contents of Home
//! are drawn straight from [`HomeModel`](crate::application::home_model::HomeModel) by the card
//! view (`presentation::components::home_view`), not by a directory listing; if the list held the
//! same things a second time, there would be a question of "which one is right". It also has no
//! expand toggle in the tree (the same as Home in Explorer's navigation pane).
//!
//! Read-only (`as_writable` / `as_compressible` are `None`).

use crate::domain::file_system::FileItem;

/// The pseudo path of `home://` itself.
pub const HOME_ROOT_PATH: &str = "home://";

/// Builds the items directly under "Home" (`home://`) (#681).
///
/// **Always empty.** The card view draws the contents from
/// [`HomeModel`](crate::application::home_model::HomeModel), so nothing is placed on the listing
/// side. It is injected as a closure into the unified pseudo file system
/// [`SectionRootFileSystem`](crate::infrastructure::section_root_filesystem).
pub fn build_home_children() -> Vec<FileItem> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Home is shown as cards, not as a listing. Adding items here would create two display
    /// sources: the cards and the list.
    #[test]
    fn test_home_lists_nothing() {
        assert!(build_home_children().is_empty());
    }
}
