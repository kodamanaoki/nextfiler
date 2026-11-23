//! Restricts the process-wide default DLL search to System32 (#3216).
//!
//! `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)` sets the default for `LoadLibrary` /
//! `LoadLibraryEx` calls made without search flags. It removes the application directory, the
//! current directory and `PATH` from that search, so a DLL planted next to the exe (a portable
//! exe is often run from Downloads) is not picked up by a load by bare name.
//!
//! What it does not affect: loads with explicit `LOAD_LIBRARY_SEARCH_*` flags (the fallback of
//! windows-core's factory uses `LOAD_LIBRARY_SEARCH_DEFAULT_DIRS` and is reached only on
//! `REGDB_E_CLASSNOTREG`, which is not a concern here), and loads by absolute path, such as COM
//! loading an in-proc server or a shell extension from its registered path. The static imports
//! resolved before `main` are covered by `build.rs`, not by this function: the linker flag
//! `/DEPENDENTLOADFLAG:0x800` for the exe's own imports, and `/DELAYLOAD` for the imports whose
//! dependencies would otherwise be resolved before this call — a delay-loaded DLL is loaded on its
//! first call, after this, and its whole dependency tree follows the default set here.
//!
//! Accepted constraint: the default is process-wide, so it also applies to the third-party DLLs
//! that end up in the process (shell extensions, thumbnail providers, IME text services). One of
//! them that loads a helper by bare name and relies on `PATH` or the current directory to find it
//! no longer finds it inside NextFiler. Their own static imports are not affected when COM loads
//! them with `LOAD_WITH_ALTERED_SEARCH_PATH`, which searches the DLL's own folder first.

#![warn(clippy::undocumented_unsafe_blocks)]

use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};

/// Call it first in `main`, before any thread is spawned and before anything loads a DLL by name.
pub fn restrict_to_system32() -> windows::core::Result<()> {
    // SAFETY: The call only takes a flag constant and changes the process-wide default search.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) }
}
