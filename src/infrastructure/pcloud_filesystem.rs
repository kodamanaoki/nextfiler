//! pCloud cloud file system (#2534).
//!
//! Provided as a type ([`PCloudFileSystem`]) that plugs [`PCloudProvider`] into the generic
//! [`RestCloudFileSystem`](crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem).
//! pCloud is a flat-id kind (`pcloud://d<folderid>` / `pcloud://f<fileid>`, the root is `d0`), and
//! **the id prefix gives the kind**, so there is no need to try `files` and then `folders` in turn
//! as Box does.
//!
//! The pCloud API returns HTTP 200 even on failure and reports success or failure in the `result`
//! of the body (0 = success). In addition, only one of the regions (`api.pcloud.com` /
//! `eapi.pcloud.com`) works for each account, and a correct token sent to the wrong side is also
//! rejected with 2094 (invalid token). All of this is confined to one place, the provider's
//! `api_call`.

use crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem;

pub mod models;
pub mod provider;
pub(crate) mod reader;
pub(crate) mod writer;

#[cfg(test)]
#[path = "pcloud_filesystem/tests.rs"]
mod tests;

pub use provider::PCloudProvider;

/// The generic file system type for pCloud.
pub type PCloudFileSystem = RestCloudFileSystem<PCloudProvider>;
