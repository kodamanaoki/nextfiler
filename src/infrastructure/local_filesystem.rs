pub mod archive;
pub mod crud;
pub mod query;
pub mod transfer;

pub use query::LocalFileSystem;

#[cfg(test)]
#[path = "local_filesystem/tests.rs"]
mod tests;
