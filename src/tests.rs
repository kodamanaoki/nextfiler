pub mod abnormal_names;
/// Leaves the faulting test's name and a minidump when a native fault kills the `--lib` test
/// binary (#3087).
#[cfg(test)]
mod crash_report;
pub mod i18n;
pub mod links;
pub mod long_paths;
pub mod mocks;
pub mod modal_pump;
pub mod recycle_bin;
pub mod source;
pub mod temp_files;
pub mod wait;
pub mod zip_fixtures;
