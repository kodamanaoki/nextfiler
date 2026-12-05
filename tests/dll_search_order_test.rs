//! DLLs next to the executable must not be loaded before the system copies (#3216).
//!
//! A portable exe is often run from Downloads, and a DLL planted in that folder would be found
//! first by a load by bare name, or by a static import that is not a KnownDLL (uxtheme, dwmapi,
//! propsys, crypt32, ...) — or by a dependency of a System32 DLL the exe imports. Four layers guard
//! it:
//!
//! - the linker flag `/DEPENDENTLOADFLAG:0x800` (`build.rs`) for the exe's own static imports —
//!   read back from the load config directory of the built exe;
//! - `/DELAYLOAD` (`build.rs`) for every import whose dependency tree leaves the KnownDLLs, so it
//!   is loaded after `main` has restricted the search — pinned by an allowlist of the static
//!   imports, by a check of the export forwarders they resolve through, and by a check that every
//!   listed DLL is still imported (a stale entry makes the linker warn LNK4199, #3358);
//! - `infrastructure::dll_search::restrict_to_system32` as the first statement of `main` for the
//!   loads by name (`main.rs` is read as text, since the exe cannot be run here);
//! - no production code loading a DLL by bare name with `LoadLibraryW` / `LoadLibraryA`.
//!
//! Measured on 2026-11-23 with copies of System32 DLLs planted next to the exe: with the linker
//! flag and `SetDefaultDllDirectories` alone, six DLLs (ncrypt, DPAPI, CRYPTBASE, SSPICLI, UMPDC,
//! NTASN1) were still taken from the exe's folder before `main`; with the delay loads, none.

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
         `cargo:rustc-link-arg-bin=nextfiler=/DEPENDENTLOADFLAG:0x800` in build.rs was dropped or \
         overridden"
    );
}

/// A PE32+ image read from disk, enough to list its imports and its export forwarders.
struct Pe {
    bytes: Vec<u8>,
    sections: usize,
    section_count: usize,
    data_directory: usize,
}

impl Pe {
    fn read(path: &Path) -> Pe {
        let bytes =
            fs::read(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        let pe = u32_at(&bytes, 0x3C);
        assert_eq!(
            &bytes[pe..pe + 4],
            b"PE\0\0",
            "{}: no PE signature",
            path.display()
        );
        let coff = pe + 4;
        let optional = coff + 20;
        assert_eq!(
            u16_at(&bytes, optional),
            0x20B,
            "{}: not a PE32+",
            path.display()
        );
        Pe {
            section_count: u16_at(&bytes, coff + 2),
            sections: optional + u16_at(&bytes, coff + 16),
            data_directory: optional + 112,
            bytes,
        }
    }

    /// (RVA, size) of a data directory entry.
    fn directory(&self, index: usize) -> (usize, usize) {
        let entry = self.data_directory + index * 8;
        (u32_at(&self.bytes, entry), u32_at(&self.bytes, entry + 4))
    }

    fn offset(&self, rva: usize) -> usize {
        rva_to_offset(&self.bytes, self.sections, self.section_count, rva)
    }

    fn c_string(&self, rva: usize) -> String {
        let start = self.offset(rva);
        let end = self.bytes[start..].iter().position(|&b| b == 0).unwrap() + start;
        String::from_utf8_lossy(&self.bytes[start..end]).into_owned()
    }

    /// The static imports: lowercase DLL name and the names of the symbols imported by name.
    fn static_imports(&self) -> Vec<(String, Vec<String>)> {
        let (rva, _) = self.directory(1);
        let mut imports = Vec::new();
        if rva == 0 {
            return imports;
        }
        let mut descriptor = self.offset(rva);
        loop {
            let name_rva = u32_at(&self.bytes, descriptor + 12);
            if name_rva == 0 {
                break;
            }
            let dll = self.c_string(name_rva).to_ascii_lowercase();
            // OriginalFirstThunk, or FirstThunk when the linker left the former empty.
            let thunks = match u32_at(&self.bytes, descriptor) {
                0 => u32_at(&self.bytes, descriptor + 16),
                t => t,
            };
            let mut symbols = Vec::new();
            let mut thunk = self.offset(thunks);
            loop {
                let entry = u64::from_le_bytes(self.bytes[thunk..thunk + 8].try_into().unwrap());
                if entry == 0 {
                    break;
                }
                // The high bit marks an import by ordinal, which has no name to look up.
                if entry & (1 << 63) == 0 {
                    // IMAGE_IMPORT_BY_NAME: a 2-byte hint, then the name.
                    symbols.push(self.c_string(entry as usize + 2));
                }
                thunk += 8;
            }
            imports.push((dll, symbols));
            descriptor += 20;
        }
        imports
    }

    /// The lowercase DLL names of the delay imports.
    fn delay_imports(&self) -> Vec<String> {
        let (rva, _) = self.directory(13);
        let mut names = Vec::new();
        if rva == 0 {
            return names;
        }
        let mut descriptor = self.offset(rva);
        loop {
            let name_rva = u32_at(&self.bytes, descriptor + 4);
            if name_rva == 0 {
                break;
            }
            names.push(self.c_string(name_rva).to_ascii_lowercase());
            descriptor += 32;
        }
        names
    }

    /// The exports that are forwarded elsewhere: export name → forwarder (`DLL.Symbol`).
    fn forwarders(&self) -> std::collections::HashMap<String, String> {
        let (rva, size) = self.directory(0);
        let mut forwarders = std::collections::HashMap::new();
        if rva == 0 {
            return forwarders;
        }
        let dir = self.offset(rva);
        let name_count = u32_at(&self.bytes, dir + 24);
        let functions = self.offset(u32_at(&self.bytes, dir + 28));
        let names = self.offset(u32_at(&self.bytes, dir + 32));
        let ordinals = self.offset(u32_at(&self.bytes, dir + 36));
        for i in 0..name_count {
            let name = self.c_string(u32_at(&self.bytes, names + i * 4));
            let index = u16_at(&self.bytes, ordinals + i * 2);
            let target = u32_at(&self.bytes, functions + index * 4);
            // An address inside the export directory itself is a forwarder string.
            if target >= rva && target < rva + size {
                forwarders.insert(name, self.c_string(target));
            }
        }
        forwarders
    }
}

/// The static imports `nextfiler.exe` may keep: the loader resolves each of them without
/// searching the exe's folder.
///
/// What this does not prove: a KnownDLL's export forwarders and its DllMain's delay loads can
/// still leave the KnownDLLs. The forwarders of the functions the app imports are checked by
/// `the_static_imports_of_the_app_do_not_forward_out_of_the_known_dlls`; the DllMain delay loads
/// are covered only by the measurement in the module doc.
///
/// - KnownDLLs are mapped from the `\KnownDlls` section;
/// - `ntdll.dll` is in every process before the exe is;
/// - `comctl32.dll` is the side-by-side v6 from WinSxS, chosen by the manifest;
/// - `bcryptprimitives.dll` (`ProcessPrng`, Rust's std) is taken from System32 by the exe's
///   `/DEPENDENTLOADFLAG:0x800` and imports only `ntdll` and API sets.
///
/// Anything else must be in `DELAY_LOADED_DLLS` of `build.rs`.
const STATIC_IMPORTS_ALLOWED: &[&str] = &[
    "bcryptprimitives.dll",
    "combase.dll",
    "comctl32.dll",
    "gdi32.dll",
    "gdiplus.dll",
    "kernel32.dll",
    "ntdll.dll",
    "ole32.dll",
    "oleaut32.dll",
    "setupapi.dll",
    "shell32.dll",
    "shlwapi.dll",
    "user32.dll",
    "ws2_32.dll",
];

/// An API set (`api-ms-win-*`), resolved by the loader's schema to a host that is always loaded.
/// `ext-ms-*` sets are not included: their hosts need not be KnownDLLs.
fn is_api_set(dll: &str) -> bool {
    dll.starts_with("api-ms-win-")
}

/// The forwarder target (`DLL.Symbol`) when it leads out of the KnownDLLs, ntdll and API sets.
fn forward_escape<'a>(target: &'a str, known: &[String]) -> Option<&'a str> {
    let dll = format!(
        "{}.dll",
        target.split('.').next().unwrap().to_ascii_lowercase()
    );
    let safe = is_api_set(&dll) || dll == "ntdll.dll" || known.contains(&dll);
    (!safe).then_some(target)
}

/// The KnownDLLs of this machine (lowercase), from the registry.
fn known_dlls() -> Vec<String> {
    let out = std::process::Command::new("reg")
        .args([
            "query",
            r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\KnownDLLs",
        ])
        .output()
        .expect("cannot run reg.exe");
    let text = String::from_utf8_lossy(&out.stdout);
    let known: Vec<String> = text
        .lines()
        .filter_map(|l| l.split("REG_SZ").nth(1))
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| v.ends_with(".dll"))
        .collect();
    // If the reading breaks and yields nothing, every forwarder below would look unsafe — or,
    // worse, a changed check could pass vacuously.
    assert!(
        known.iter().any(|d| d == "kernel32.dll"),
        "the KnownDLLs could not be read from the registry: {text}"
    );
    known
}

fn app_exe() -> Pe {
    Pe::read(Path::new(env!("CARGO_BIN_EXE_nextfiler")))
}

#[test]
fn the_app_exe_imports_statically_only_what_resolves_without_its_folder() {
    let exe = app_exe();
    let imports = exe.static_imports();
    // If the reading breaks and yields nothing, the check below passes vacuously.
    assert!(
        imports.iter().any(|(dll, _)| dll == "kernel32.dll"),
        "the import table of the app could not be read (kernel32.dll not found)"
    );
    let delayed = exe.delay_imports();
    assert!(
        delayed.iter().any(|d| d == "advapi32.dll"),
        "advapi32.dll is not delay-loaded ({delayed:?}): `/DELAYLOAD` in build.rs was dropped"
    );

    let unexpected: Vec<&String> = imports
        .iter()
        .map(|(dll, _)| dll)
        .filter(|d| !is_api_set(d) && !STATIC_IMPORTS_ALLOWED.contains(&d.as_str()))
        .collect();
    assert!(
        unexpected.is_empty(),
        "nextfiler.exe imports {unexpected:?} statically. A DLL that is not a KnownDLL is \
         resolved before `main`, and its dependencies are searched in the exe's folder first \
         (#3216). Add it to DELAY_LOADED_DLLS in build.rs, or, if the loader resolves it and its \
         whole tree without the exe's folder, to STATIC_IMPORTS_ALLOWED here with the reason"
    );
}

/// The DLL names in `DELAY_LOADED_DLLS` of `build.rs`, read as text (a build script cannot be
/// linked into a test).
fn delay_loaded_dlls_of_build_rs() -> Vec<String> {
    let path = common::repo_root().join("build.rs");
    let src = fs::read_to_string(&path).unwrap();
    let start = src
        .find("const DELAY_LOADED_DLLS")
        .expect("`const DELAY_LOADED_DLLS` not found in build.rs");
    let list = &src[start..];
    let open = list
        .find("= &[")
        .expect("no `= &[` after DELAY_LOADED_DLLS");
    let close = list[open..]
        .find("];")
        .expect("no `];` closing DELAY_LOADED_DLLS")
        + open;
    list[open..close]
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_ascii_lowercase)
        .collect()
}

#[test]
fn every_delay_loaded_dll_is_imported_by_the_app() {
    let listed = delay_loaded_dlls_of_build_rs();
    // If the reading breaks and yields nothing, the check below passes vacuously.
    assert!(
        listed.iter().any(|d| d == "advapi32.dll"),
        "DELAY_LOADED_DLLS could not be read from build.rs (advapi32.dll not found): {listed:?}"
    );
    let delayed = app_exe().delay_imports();
    let stale: Vec<&String> = listed.iter().filter(|d| !delayed.contains(d)).collect();
    assert!(
        stale.is_empty(),
        "DELAY_LOADED_DLLS in build.rs lists {stale:?}, which nextfiler.exe does not import \
         (its delay imports: {delayed:?}). The linker ignores the entry and warns LNK4199 on \
         every build (#3358). Remove it from the list"
    );
}

#[test]
fn the_static_imports_of_the_app_do_not_forward_out_of_the_known_dlls() {
    let known = known_dlls();
    let system = system_dir();

    // Positive control: the forwarder this check was written for must be seen as an escape. If
    // the export table is misread (no forwarders found), every import would look safe.
    let advapi32 = Pe::read(&system.join("advapi32.dll")).forwarders();
    let control = advapi32
        .get("SystemFunction036")
        .and_then(|target| forward_escape(target, &known));
    assert!(
        control.is_some(),
        "advapi32!SystemFunction036 is not recognized as forwarded out of the KnownDLLs \
         (forwarders read: {}); the check below cannot be trusted",
        advapi32.len()
    );

    let mut checked = 0;
    let mut forwarded = 0;
    let mut escapes = Vec::new();
    for (dll, symbols) in app_exe().static_imports() {
        // API sets are resolved by the loader's schema; ntdll forwards nowhere; comctl32 is the
        // side-by-side copy, not the System32 one this would read.
        if is_api_set(&dll) || dll == "ntdll.dll" || dll == "comctl32.dll" {
            continue;
        }
        let forwarders = Pe::read(&system.join(&dll)).forwarders();
        for symbol in symbols {
            checked += 1;
            let Some(target) = forwarders.get(&symbol) else {
                continue;
            };
            forwarded += 1;
            if let Some(escape) = forward_escape(target, &known) {
                escapes.push(format!("{dll}!{symbol} -> {escape}"));
            }
        }
    }
    // kernel32 alone forwards a dozen of the functions the app imports to ntdll.
    assert!(
        checked > 100 && forwarded > 0,
        "only {checked} imported symbols were checked, {forwarded} of them forwarded"
    );
    assert!(
        escapes.is_empty(),
        "statically imported functions are forwarded to DLLs that are not KnownDLLs: {escapes:?}. \
         The forwarder is resolved before `main` with the exe's folder searched first (#3216; \
         advapi32!SystemFunction036 -> CRYPTBASE was one). Delay-load the importing DLL \
         (DELAY_LOADED_DLLS in build.rs)"
    );
}

/// Frees the loaded modules and deletes the planted files, even when the probe panics.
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

/// Set on the child process that runs [`planted_dll_probe`].
const PROBE_CHILD_ENV: &str = "NEXTFILER_DLL_PLANT_PROBE";

/// The planting runs in a copy of this test exe inside a fresh temporary folder, as a child
/// process: copying DLLs into the shared test output folder could overwrite a file of the same
/// name there (and the cleanup would then delete it), and another test process using that folder
/// would race with it. The restriction is process-wide, so the child also keeps it away from the
/// other tests of this binary.
#[test]
fn restricting_the_search_skips_a_dll_planted_next_to_the_exe() {
    const NAME: &str = "restricting_the_search_skips_a_dll_planted_next_to_the_exe";
    if std::env::var_os(PROBE_CHILD_ENV).is_some() {
        planted_dll_probe();
        return;
    }
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let exe = dir.path().join("dll_search_probe.exe");
    fs::copy(std::env::current_exe().unwrap(), &exe)
        .unwrap_or_else(|e| panic!("cannot copy the test exe to {}: {e}", exe.display()));
    let out = std::process::Command::new(&exe)
        .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
        .env(PROBE_CHILD_ENV, "1")
        .output()
        .expect("cannot run the copied test exe");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "the probe failed in {}:\n{stdout}\n{stderr}",
        dir.path().display()
    );
    // If the filter matched nothing, the child would succeed without running the probe.
    assert!(
        stdout.contains("1 passed"),
        "the probe did not run in the child:\n{stdout}\n{stderr}"
    );
}

/// Plants copies of two System32 DLLs next to the running exe: a load by name takes the planted
/// copy before `restrict_to_system32`, and the System32 one after it.
fn planted_dll_probe() {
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
