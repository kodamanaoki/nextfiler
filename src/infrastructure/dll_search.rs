//! Restricts the process-wide default DLL search to System32 (#3216).
//!
//! `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)` sets the default for `LoadLibrary` /
//! `LoadLibraryEx` calls made without search flags. It removes the application directory, the
//! current directory and `PATH` from that search, so a DLL planted next to the exe (a portable
//! exe is often run from Downloads) is not picked up by a load by bare name.
//!
//! What it does not affect: loads with explicit `LOAD_LIBRARY_SEARCH_*` flags (the fallback of
//! windows-core's factory uses `LOAD_LIBRARY_SEARCH_DEFAULT_DIRS` and is reached only on
//! `REGDB_E_CLASSNOTREG`, which is not a concern here), and loads by absolute path (COM in-proc
//! servers and shell extensions). The static imports resolved before `main` are covered by the
//! linker flag `/DEPENDENTLOADFLAG:0x800` in `build.rs`, not by this function.

#![warn(clippy::undocumented_unsafe_blocks)]

use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};

/// Call it first in `main`, before any thread is spawned and before anything loads a DLL by name.
pub fn restrict_to_system32() -> windows::core::Result<()> {
    // SAFETY: The call only takes a flag constant and changes the process-wide default search.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) }
}
