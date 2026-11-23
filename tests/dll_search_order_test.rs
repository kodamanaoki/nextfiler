//! DLLs next to the executable must not be loaded before the system copies (#3216).
//!
//! A portable exe is often run from Downloads, and a DLL planted in that folder would be found
//! first by a load by bare name, or by a static import that is not a KnownDLL (uxtheme, dwmapi,
//! propsys, crypt32, ...). Three layers guard it:
//!
//! - the linker flag `/DEPENDENTLOADFLAG:0x800` (`build.rs`) for the static imports resolved before
//!   `main` — read back from the load config directory of the built exe;
//! - `infrastructure::dll_search::restrict_to_system32` as the first statement of `main` for the
//!   loads by name (`main.rs` is read as text, since the exe cannot be run here);
//! - no production code loading a DLL by bare name with `LoadLibraryW` / `LoadLibraryA`.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW, LoadLibraryW};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::core::HSTRING;

fn u16_at(bytes: &[u8], offset: usize) -> usize {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]]) as usize
}

fn u32_at(bytes: &[u8], offset: usize) -> usize {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize
}

/// Converts an RVA into a position in the file.
fn rva_to_offset(bytes: &[u8], sections: usize, count: usize, rva: usize) -> usize {
    for i in 0..count {
        let header = sections + i * 40;
        let virtual_size = u32_at(bytes, header + 8);
        let virtual_address = u32_at(bytes, header + 12);
        let raw_size = u32_at(bytes, header + 16);
        let raw_pointer = u32_at(bytes, header + 20);
        if rva >= virtual_address && rva < virtual_address + virtual_size.max(raw_size) {
            return rva - virtual_address + raw_pointer;
        }
    }
    panic!("RVA {rva:#x} does not fall in any section");
}

#[test]
fn the_app_exe_restricts_its_static_imports_to_system32() {
    let exe = env!("CARGO_BIN_EXE_nextfiler");
    let bytes = fs::read(exe).unwrap_or_else(|e| panic!("cannot read {exe}: {e}"));
    let pe = u32_at(&bytes, 0x3C);
    assert_eq!(&bytes[pe..pe + 4], b"PE\0\0", "no PE signature");
    let coff = pe + 4;
    let section_count = u16_at(&bytes, coff + 2);
    let optional = coff + 20;
    assert_eq!(u16_at(&bytes, optional), 0x20B, "not a PE32+");
    let sections = optional + u16_at(&bytes, coff + 16);
    let data_directory = optional + 112;

    // Data directory index 10 = IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG.
    let rva = u32_at(&bytes, data_directory + 10 * 8);
    assert_ne!(
        rva, 0,
        "{exe} has no load config directory, so DependentLoadFlags cannot be set"
    );
    let config = rva_to_offset(&bytes, sections, section_count, rva);
    let size = u32_at(&bytes, config);
    assert!(
        size >= 0x50,
        "the load config directory of {exe} is {size:#x} bytes, too small to hold DependentLoadFlags"
    );
    // IMAGE_LOAD_CONFIG_DIRECTORY64.DependentLoadFlags
    let flags = u16_at(&bytes, config + 0x4E);
    assert_eq!(
        flags, 0x0800,
        "DependentLoadFlags of {exe} is {flags:#x}, expected LOAD_LIBRARY_SEARCH_SYSTEM32 (0x800). \
         `cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800` in build.rs was dropped or overridden"
    );
}

/// Frees the loaded modules and deletes the planted files, even when the test panics (the deps
/// directory is shared with the other test binaries).
struct Cleanup {
    modules: Vec<HMODULE>,
    files: Vec<PathBuf>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        for m in &self.modules {
            // SAFETY: The handle came from a successful `LoadLibraryW` and is freed once.
            unsafe {
                let _ = FreeLibrary(*m);
            }
        }
        for f in &self.files {
            let _ = fs::remove_file(f);
        }
    }
}

fn system_dir() -> PathBuf {
    let mut buf = [0u16; 512];
    // SAFETY: `buf` is a valid writable buffer.
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    assert!(n > 0 && n < buf.len(), "GetSystemDirectoryW failed");
    PathBuf::from(String::from_utf16_lossy(&buf[..n]))
}

fn module_path(m: HMODULE) -> String {
    let mut buf = [0u16; 1024];
    // SAFETY: `buf` is a valid writable buffer and `m` is a loaded module.
    let n = unsafe { GetModuleFileNameW(Some(m), &mut buf) } as usize;
    assert!(n > 0, "GetModuleFileNameW failed");
    String::from_utf16_lossy(&buf[..n])
}

fn is_loaded(name: &str) -> bool {
    // SAFETY: A valid NUL-terminated wide string.
    unsafe { GetModuleHandleW(&HSTRING::from(name)) }.is_ok()
}

fn same_dir(path: &str, dir: &Path) -> bool {
    let parent = Path::new(path)
        .parent()
        .map(|p| p.to_string_lossy().to_lowercase());
    parent.as_deref() == Some(dir.to_string_lossy().to_lowercase().as_str())
}

#[test]
fn restricting_the_search_skips_a_dll_planted_next_to_the_exe() {
    // Not KnownDLLs (a KnownDLL is always taken from System32 and could not be planted).
    const CANDIDATES: &[&str] = &[
        "wtsapi32.dll",
        "netapi32.dll",
        "dbghelp.dll",
        "winhttp.dll",
        "version.dll",
        "wkscli.dll",
        "dsparse.dll",
        "cabinet.dll",
    ];
    let system = system_dir();
    let exe_dir = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let usable: Vec<&str> = CANDIDATES
        .iter()
        .copied()
        .filter(|n| system.join(n).exists() && !is_loaded(n))
        .collect();
    assert!(
        usable.len() >= 2,
        "fewer than two candidate DLLs are usable on this machine: {usable:?}"
    );
    let (a, b) = (usable[0], usable[1]);

    let mut cleanup = Cleanup {
        modules: Vec::new(),
        files: Vec::new(),
    };
    for name in [a, b] {
        let planted = exe_dir.join(name);
        fs::copy(system.join(name), &planted)
            .unwrap_or_else(|e| panic!("cannot plant {}: {e}", planted.display()));
        cleanup.files.push(planted);
    }

    // Control: with the default search the planted copy next to the exe wins. If it does not, the
    // instrument is broken and the check below would pass vacuously.
    // SAFETY: A valid NUL-terminated wide string; the DLL is a copy of a System32 one.
    let control = unsafe { LoadLibraryW(&HSTRING::from(a)) }.expect("control load failed");
    cleanup.modules.push(control);
    let control_path = module_path(control);
    assert!(
        same_dir(&control_path, &exe_dir),
        "control: {a} was loaded from {control_path}, not from the exe directory {}. Planting a \
         DLL does not influence the search here, so this test cannot prove anything",
        exe_dir.display()
    );

    nextfiler::infrastructure::dll_search::restrict_to_system32().unwrap();

    // SAFETY: As above.
    let restricted = unsafe { LoadLibraryW(&HSTRING::from(b)) }.expect("restricted load failed");
    cleanup.modules.push(restricted);
    let restricted_path = module_path(restricted);
    assert!(
        same_dir(&restricted_path, &system),
        "{b} was loaded from {restricted_path} after restrict_to_system32; expected System32 ({})",
        system.display()
    );
}

#[test]
fn main_restricts_the_dll_search_before_anything_else() {
    let path = common::repo_root().join("src/main.rs");
    let src = fs::read_to_string(&path).unwrap();
    assert!(
        !src.contains("#[tokio::main]"),
        "#[tokio::main] starts the runtime (and its threads) before the first statement of `main`. \
         Build the runtime by hand after `restrict_to_system32` (#3216)"
    );
    let start = src
        .find("fn main(")
        .expect("`fn main(` not found in src/main.rs");
    let body = &src[start..];
    let open = body.find('{').expect("no body of main");
    let first = body[open + 1..]
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("//"))
        .expect("main has no statement");
    assert!(
        first.contains("dll_search::restrict_to_system32()"),
        "the first statement of `main` must be `dll_search::restrict_to_system32()` (#3216), but \
         it is: {first}"
    );
}

#[test]
fn no_load_library_by_bare_name_in_production_code() {
    let mut hits = Vec::new();
    for path in common::rust_files() {
        let rel = common::rel(&path);
        if !rel.starts_with("src/") || rel.starts_with("src/tests/") {
            continue;
        }
        let src = fs::read_to_string(&path).unwrap();
        let masked = common::lex(&src).masked;
        // The flags override the process default set by `restrict_to_system32` and put the exe's
        // folder (or, for a load by bare name, the standard search order) back into the search.
        for needle in [
            "LoadLibraryW(",
            "LoadLibraryA(",
            "LoadLibraryExA(",
            "LOAD_LIBRARY_SEARCH_DEFAULT_DIRS",
            "LOAD_LIBRARY_SEARCH_APPLICATION_DIR",
            "LOAD_WITH_ALTERED_SEARCH_PATH",
        ] {
            let mut from = 0;
            while let Some(i) = masked[from..].find(needle) {
                let at = from + i;
                hits.push(format!("{rel}:{}: {needle}", common::line_of(&src, at)));
                from = at + needle.len();
            }
        }
    }
    assert!(
        hits.is_empty(),
        "production code loads a DLL by bare name or with a search flag that includes the exe's \
         folder (#3216), so a DLL planted there is found first. \
         Use `LoadLibraryExW(.., LOAD_LIBRARY_SEARCH_SYSTEM32)`:\n{}",
        hits.join("\n")
    );
}
