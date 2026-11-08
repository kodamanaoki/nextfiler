//! The app is built for the GUI subsystem (#2998).
//!
//! Without `#![windows_subsystem = "windows"]` in `src/main.rs` the exe is a console program, and
//! Windows opens an empty console window next to the main window whenever it is started from
//! Explorer, a shortcut or the context menu. Started from a terminal (`cargo run`, the
//! `run-nextfiler` driver) nothing looks wrong, so **running it locally does not reveal the
//! problem**.
//!
//! The attribute applies to every profile, so the debug exe is read here: limiting it to release
//! with `cfg_attr(not(debug_assertions), ...)` would put the debug exe that app verification and
//! the development context-menu entry use back on the console subsystem, and this test fails.

use std::fs;
use std::path::Path;

/// `IMAGE_SUBSYSTEM_WINDOWS_GUI`.
const SUBSYSTEM_WINDOWS_GUI: u16 = 2;
/// `IMAGE_SUBSYSTEM_WINDOWS_CUI`.
const SUBSYSTEM_WINDOWS_CUI: u16 = 3;

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn u32_at(bytes: &[u8], offset: usize) -> usize {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize
}

/// The `Subsystem` field of the optional header of a PE32+.
fn subsystem(exe: &Path) -> u16 {
    let bytes = fs::read(exe).unwrap_or_else(|e| panic!("cannot read {}: {e}", exe.display()));
    let pe = u32_at(&bytes, 0x3C);
    assert_eq!(&bytes[pe..pe + 4], b"PE\0\0", "no PE signature");
    let optional = pe + 4 + 20;
    assert_eq!(u16_at(&bytes, optional), 0x20B, "not a PE32+");
    u16_at(&bytes, optional + 68)
}

#[test]
fn app_exe_is_built_for_the_gui_subsystem() {
    let exe = Path::new(env!("CARGO_BIN_EXE_nextfiler"));
    assert_eq!(
        subsystem(exe),
        SUBSYSTEM_WINDOWS_GUI,
        "{} is not a GUI-subsystem exe; Windows opens a console window next to the main window \
         when it is started from Explorer. Check `#![windows_subsystem = \"windows\"]` in \
         src/main.rs (for every profile, not only release)",
        exe.display()
    );
}

/// The development tools stay console programs: they print to the terminal they are run from.
/// It also shows that the field read above is the subsystem — if the offset were wrong, the two
/// exes would not differ.
#[test]
fn development_tools_stay_on_the_console_subsystem() {
    let exe = Path::new(env!("CARGO_BIN_EXE_gen_third_party_licenses"));
    assert_eq!(subsystem(exe), SUBSYSTEM_WINDOWS_CUI, "{}", exe.display());
}
