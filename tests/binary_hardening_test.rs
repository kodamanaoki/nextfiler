//! The executable keeps its exploit mitigations (#3204).
//!
//! ASLR with high-entropy addresses and DEP are the linker's defaults; Control Flow Guard and CET
//! shadow stack compatibility come from the rustflags in `.cargo/config.toml`. Those flags apply
//! to debug builds and tests with the same value, so the debug `nextfiler.exe` and this test's own
//! exe are read here. A dropped flag fails, and so does the environment variable `RUSTFLAGS` /
//! `CARGO_ENCODED_RUSTFLAGS`, which replaces the configured rustflags instead of adding to them.
//!
//! Nothing here can be seen by running the app: an exe without the mitigations starts and works
//! exactly the same.

use std::fs;
use std::path::Path;

const IMAGE_DLLCHARACTERISTICS_HIGH_ENTROPY_VA: usize = 0x0020;
const IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE: usize = 0x0040;
const IMAGE_DLLCHARACTERISTICS_NX_COMPAT: usize = 0x0100;
const IMAGE_DLLCHARACTERISTICS_GUARD_CF: usize = 0x4000;
const IMAGE_GUARD_CF_INSTRUMENTED: usize = 0x0100;
const IMAGE_GUARD_CF_FUNCTION_TABLE_PRESENT: usize = 0x0400;
// CET exists only on x86-64, so everything that reads it is compiled there only (an ARM64 build
// would otherwise fail `clippy -D warnings` on dead code).
#[cfg(target_arch = "x86_64")]
const IMAGE_DEBUG_TYPE_EX_DLLCHARACTERISTICS: usize = 20;
#[cfg(target_arch = "x86_64")]
const IMAGE_DLLCHARACTERISTICS_EX_CET_COMPAT: usize = 0x0001;

fn u16_at(bytes: &[u8], offset: usize) -> usize {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]]) as usize
}

fn u32_at(bytes: &[u8], offset: usize) -> usize {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

/// What the tests below read from a PE32+ image.
struct Mitigations {
    dll_characteristics: usize,
    /// `GuardFlags` and `GuardCFFunctionCount` of the load configuration.
    guard_flags: usize,
    guard_function_count: u64,
    /// The flags of the `EX_DLLCHARACTERISTICS` debug entry, `None` when the entry is absent.
    #[cfg(target_arch = "x86_64")]
    ex_dll_characteristics: Option<usize>,
}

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

fn read_mitigations(exe: &Path) -> Mitigations {
    let bytes = fs::read(exe).unwrap_or_else(|e| panic!("cannot read {}: {e}", exe.display()));
    let pe = u32_at(&bytes, 0x3C);
    assert_eq!(&bytes[pe..pe + 4], b"PE\0\0", "no PE signature");
    let coff = pe + 4;
    let section_count = u16_at(&bytes, coff + 2);
    let optional = coff + 20;
    assert_eq!(u16_at(&bytes, optional), 0x20B, "not a PE32+");
    let sections = optional + u16_at(&bytes, coff + 16);
    let data_directory = optional + 112;
    let dll_characteristics = u16_at(&bytes, optional + 70);

    // IMAGE_LOAD_CONFIG_DIRECTORY64: GuardCFFunctionCount at 0x88, GuardFlags at 0x90.
    let load_config_rva = u32_at(&bytes, data_directory + 10 * 8);
    assert_ne!(
        load_config_rva,
        0,
        "{} has no load configuration",
        exe.display()
    );
    let load_config = rva_to_offset(&bytes, sections, section_count, load_config_rva);
    assert!(
        u32_at(&bytes, load_config) >= 0x94,
        "the load configuration of {} is too short to hold GuardFlags",
        exe.display()
    );
    let guard_function_count = u64_at(&bytes, load_config + 0x88);
    let guard_flags = u32_at(&bytes, load_config + 0x90);

    // IMAGE_DEBUG_DIRECTORY entries are 28 bytes: Type at 12, SizeOfData at 16, PointerToRawData
    // at 24.
    #[cfg(target_arch = "x86_64")]
    let ex_dll_characteristics = {
        let debug_rva = u32_at(&bytes, data_directory + 6 * 8);
        let debug_size = u32_at(&bytes, data_directory + 6 * 8 + 4);
        let mut found = None;
        if debug_rva != 0 {
            let debug = rva_to_offset(&bytes, sections, section_count, debug_rva);
            for entry in (debug..debug + debug_size).step_by(28) {
                if u32_at(&bytes, entry + 12) == IMAGE_DEBUG_TYPE_EX_DLLCHARACTERISTICS
                    && u32_at(&bytes, entry + 16) >= 4
                {
                    found = Some(u32_at(&bytes, u32_at(&bytes, entry + 24)));
                }
            }
        }
        found
    };

    Mitigations {
        dll_characteristics,
        guard_flags,
        guard_function_count,
        #[cfg(target_arch = "x86_64")]
        ex_dll_characteristics,
    }
}

fn assert_has_aslr_and_dep(exe: &Path) {
    let m = read_mitigations(exe);
    for (flag, name) in [
        (IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE, "DYNAMIC_BASE (ASLR)"),
        (IMAGE_DLLCHARACTERISTICS_HIGH_ENTROPY_VA, "HIGH_ENTROPY_VA"),
        (IMAGE_DLLCHARACTERISTICS_NX_COMPAT, "NX_COMPAT (DEP)"),
    ] {
        assert!(
            m.dll_characteristics & flag != 0,
            "{} is not marked {name} (DllCharacteristics {:#06x})",
            exe.display(),
            m.dll_characteristics
        );
    }
}

fn assert_has_control_flow_guard(exe: &Path) {
    let m = read_mitigations(exe);
    // The CRT's guard check stub sets CF_INSTRUMENTED even in an image built without the flag, so
    // the image bit and a non-empty function table are what tell the two apart (measured on
    // v0.1.1: GuardFlags 0x100, 0 functions, no GUARD_CF).
    assert!(
        m.dll_characteristics & IMAGE_DLLCHARACTERISTICS_GUARD_CF != 0,
        "{} is not marked GUARD_CF (DllCharacteristics {:#06x}): `-C control-flow-guard` in \
         .cargo/config.toml was dropped, or RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS overrode it",
        exe.display(),
        m.dll_characteristics
    );
    let wanted = IMAGE_GUARD_CF_INSTRUMENTED | IMAGE_GUARD_CF_FUNCTION_TABLE_PRESENT;
    assert_eq!(
        m.guard_flags & wanted,
        wanted,
        "{} has GuardFlags {:#x} without an instrumented function table",
        exe.display(),
        m.guard_flags
    );
    assert!(
        m.guard_function_count > 0,
        "{} has an empty CFG function table",
        exe.display()
    );
}

#[cfg(target_arch = "x86_64")]
fn assert_is_cet_compatible(exe: &Path) {
    let m = read_mitigations(exe);
    let flags = m.ex_dll_characteristics.unwrap_or_else(|| {
        panic!(
            "{} has no EX_DLLCHARACTERISTICS debug entry: `/CETCOMPAT` in .cargo/config.toml was \
             dropped, or RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS overrode it",
            exe.display()
        )
    });
    assert!(
        flags & IMAGE_DLLCHARACTERISTICS_EX_CET_COMPAT != 0,
        "{} is not marked CET_COMPAT (extended DllCharacteristics {flags:#x})",
        exe.display()
    );
}

fn app() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_nextfiler"))
}

#[test]
fn the_app_keeps_aslr_high_entropy_and_dep() {
    assert_has_aslr_and_dep(app());
}

#[test]
fn the_app_is_built_with_control_flow_guard() {
    assert_has_control_flow_guard(app());
}

/// The test exe is linked with the same rustflags as the app; reading a second image makes the
/// check independent of how the `nextfiler` bin target happens to be linked.
#[test]
fn the_test_build_is_built_with_control_flow_guard() {
    let exe = std::env::current_exe().expect("cannot find the location of the test exe");
    assert_has_control_flow_guard(&exe);
}

/// The C/C++ of the `-sys` crates gets `/guard:cf` only through `[env]` in `.cargo/config.toml`,
/// and the image cannot show it: the linker marks the image `GUARD_CF` even when a C object was
/// compiled without CFG. Cargo passes `[env]` to rustc as well, so the values the build scripts
/// saw are visible here at compile time. It fails when the entries are dropped, or when the
/// environment already holds a value of the same name without the flag (that value wins).
#[cfg(target_arch = "x86_64")]
#[test]
fn the_c_code_of_the_dependencies_is_compiled_with_control_flow_guard() {
    for (name, value) in [
        (
            "CFLAGS_x86_64_pc_windows_msvc",
            option_env!("CFLAGS_x86_64_pc_windows_msvc"),
        ),
        (
            "CXXFLAGS_x86_64_pc_windows_msvc",
            option_env!("CXXFLAGS_x86_64_pc_windows_msvc"),
        ),
    ] {
        let value = value.unwrap_or_else(|| {
            panic!("{name} is not set: the [env] entry in .cargo/config.toml was dropped")
        });
        assert_eq!(
            last_cfg_option(value),
            Some(true),
            "{name} = {value:?} does not end with /guard:cf enabled: the environment overrides \
             the [env] entry of .cargo/config.toml"
        );
    }
}

/// Whether the last CFG option among the flags enables it: `Some(true)` for `/guard:cf`,
/// `Some(false)` for `/guard:cf-`, `None` when there is neither. `cl` takes the last of
/// conflicting options, so `/guard:cf /guard:cf-` compiles without CFG; `cc` puts these
/// target-specific flags after any plain `CFLAGS`, so they decide the matter.
#[cfg(target_arch = "x86_64")]
fn last_cfg_option(flags: &str) -> Option<bool> {
    flags
        .split_ascii_whitespace()
        .filter_map(|flag| match flag.strip_prefix(['/', '-']) {
            Some("guard:cf") => Some(true),
            Some("guard:cf-") => Some(false),
            _ => None,
        })
        .next_back()
}

#[cfg(target_arch = "x86_64")]
#[test]
fn the_last_cfg_option_decides() {
    assert_eq!(last_cfg_option("/guard:cf"), Some(true));
    assert_eq!(last_cfg_option("-guard:cf /O2"), Some(true));
    assert_eq!(last_cfg_option("/guard:cf /guard:cf-"), Some(false));
    assert_eq!(last_cfg_option("/guard:cf- /guard:cf"), Some(true));
    assert_eq!(last_cfg_option("/O2 /guard:ehcont"), None);
    assert_eq!(last_cfg_option(""), None);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn the_app_is_cet_shadow_stack_compatible() {
    assert_is_cet_compatible(app());
}
