//! Box cloud file system.
//!
//! Provided as a type ([`BoxFileSystem`]) that plugs [`BoxProvider`] into the generic
//! [`RestCloudFileSystem`](crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem).
//! Box is a flat-id kind (`box://{id}`, root `"0"`), and an id alone does not tell a file from a
//! folder, so the provider absorbs the `/folders`↔`/files` 404 fallback in each of the get,
//! update, delete and copy operations. delete/copy/move are count-based sequential loops, and the
//! generic side owns the common body (all-page collection, the count loop, the trait bridge).

use crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem;

pub mod models;
pub mod provider;
pub(crate) mod reader;
pub(crate) mod writer;

#[cfg(test)]
#[path = "box_filesystem/tests.rs"]
mod tests;

pub use provider::BoxProvider;

/// The generic file system type for Box. A type alias that keeps the existing calls
/// (`BoxFileSystem::new(auth)`) working unchanged.
pub type BoxFileSystem = RestCloudFileSystem<BoxProvider>;
