//! Concrete implementations of the providers for the item-state overlay (#479).
//!
//! Every implementation of
//! [`OverlayProvider`](crate::application::overlay_provider::OverlayProvider) involves the OS, an
//! external command or a network connection, so they live in infrastructure. They are registered
//! when `WindowServices` is initialized, and the view touches them only through the registry.

pub mod git_status;
