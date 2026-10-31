//! The Google Drive cloud file system.
//!
//! It is provided as the generic
//! [`RestCloudFileSystem`](crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem) with
//! [`GoogleDriveProvider`] plugged in (the type [`GoogleDriveFileSystem`]).
//! Google Drive is a flat-id kind (`gdrive://{id}`, root `"root"`), and the id alone tells a
//! file from a folder (`mimeType == FOLDER_MIME`), so a single `/files/{id}` request is enough to
//! fetch an item. The provider absorbs the points specific to Google Drive that differ from Box:
//! paging by the nextPageToken cursor, the multiple-parents model for move (`addParents` /
//! `removeParents` PATCH), and `size` being a JSON string. delete/copy/move are count-based
//! sequential loops, and the common body (all-page collection, the count loop, the trait bridge) is
//! handled by the generic side.

use crate::application::auth_service::AuthService;
use crate::domain::google_export::ExportFormatCell;
use crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem;
use std::sync::Arc;

pub mod models;
pub mod provider;
pub(crate) mod reader;
pub(crate) mod writer;

#[cfg(test)]
#[path = "google_drive_filesystem/tests.rs"]
mod tests;

pub use provider::GoogleDriveProvider;

/// The generic file system type for Google Drive. A type alias that keeps the existing calls
/// (`GoogleDriveFileSystem::new(auth)`) working as they are.
pub type GoogleDriveFileSystem = RestCloudFileSystem<GoogleDriveProvider>;

/// Builds the Google Drive FS with the export-format cell (#1885) plugged in.
///
/// **The app's routes go through this function alone.** There are three construction points — the
/// session restore at startup (`main`), right after sign-in (`app_messages`), and the router's lazy
/// creation (`scheme_provider`) — and all of them pass the **same cell** held by
/// [`CloudFileSystems`]. A bare `new(auth)` is frozen to the default format, so a route that must
/// reflect the settings must not call it (it is kept for tests).
///
/// [`CloudFileSystems`]: crate::application::navigator::CloudFileSystems
pub fn google_drive_filesystem(
    auth: Arc<AuthService>,
    export_formats: ExportFormatCell,
) -> GoogleDriveFileSystem {
    GoogleDriveFileSystem::new(auth)
        .with_provider_setup(|provider| provider.set_export_formats(export_formats))
}
