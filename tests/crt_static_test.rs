//! The C runtime is statically linked (#2824).
//!
//! If `+crt-static` in `.cargo/config.toml` is dropped, the release exe imports
//! `VCRUNTIME140.dll` and no longer starts on environments without the Visual C++ Redistributable.
//! Development machines usually have it installed, so **running it locally does not reveal the
//! problem.**
//!
//! The setting applies to debug builds with the same value, so here the import table of the debug
//! exe is read. It fails not only when the setting disappears but also when the environment
//! variable `RUSTFLAGS` overrides the rustflags of the setting wholesale. The exe that is actually
//! distributed is checked by `packaging/package_release.ps1` with the same rule.
//!
//! Looking only at the test's own exe is not enough. The test exe does not link the dependencies
//! that build C (aws-lc-sys / liblzma-sys / zstd-sys / unrar_sys), so even if one of them is compiled with
//! /MD and the CRTs get mixed (the linker passes it with only an LNK4098 warning), it would go
//! unnoticed. The app's own `nextfiler.exe` is read too.

use std::fs;
use std::path::Path;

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

fn c_string(bytes: &[u8], offset: usize) -> String {
    let end = bytes[offset..].iter().position(|&b| b == 0).unwrap() + offset;
    String::from_utf8_lossy(&bytes[offset..end]).into_owned()
}

/// The DLL names (lowercase) of the imports and delay imports of a PE32+.
fn imported_dlls(bytes: &[u8]) -> Vec<String> {
    let pe = u32_at(bytes, 0x3C);
    assert_eq!(&bytes[pe..pe + 4], b"PE\0\0", "no PE signature");
    let coff = pe + 4;
    let section_count = u16_at(bytes, coff + 2);
    let optional = coff + 20;
    assert_eq!(u16_at(bytes, optional), 0x20B, "not a PE32+");
    let sections = optional + u16_at(bytes, coff + 16);
    let data_directory = optional + 112;

    let mut names = Vec::new();
    // (data directory index, descriptor size, position of the name RVA inside the descriptor)
    for (index, descriptor_size, name_field) in [(1, 20, 12), (13, 32, 4)] {
        let rva = u32_at(bytes, data_directory + index * 8);
        if rva == 0 {
            continue;
        }
        let mut descriptor = rva_to_offset(bytes, sections, section_count, rva);
        loop {
            let name_rva = u32_at(bytes, descriptor + name_field);
            if name_rva == 0 {
                break;
            }
            let name = c_string(
                bytes,
                rva_to_offset(bytes, sections, section_count, name_rva),
            );
            names.push(name.to_ascii_lowercase());
            descriptor += descriptor_size;
        }
    }
    names
}

/// Whether it is a DLL brought in by a dynamically linked CRT.
fn is_dynamic_crt(dll: &str) -> bool {
    dll.starts_with("vcruntime")
        || dll.starts_with("msvcp")
        || dll.starts_with("ucrtbase")
        || dll.starts_with("api-ms-win-crt-")
}

fn assert_links_the_crt_statically(exe: &Path) {
    let bytes = fs::read(exe).unwrap_or_else(|e| panic!("cannot read {}: {e}", exe.display()));
    let dlls = imported_dlls(&bytes);

    // If the way of reading breaks and yields 0 entries, the check below passes vacuously.
    assert!(
        dlls.iter().any(|d| d == "kernel32.dll"),
        "the import table of {} could not be read (kernel32.dll not found): {dlls:?}",
        exe.display()
    );

    let crt: Vec<&String> = dlls.iter().filter(|d| is_dynamic_crt(d)).collect();
    assert!(
        crt.is_empty(),
        "{} links the C runtime dynamically: {crt:?}\n\
         Either +crt-static in .cargo/config.toml was dropped, or the environment variable \
         RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS overrode it, or a dependency that builds C is \
         compiled with /MD",
        exe.display()
    );
}

#[test]
fn the_app_links_the_crt_statically() {
    assert_links_the_crt_statically(Path::new(env!("CARGO_BIN_EXE_nextfiler")));
}

#[test]
fn the_test_build_links_the_crt_statically() {
    let exe = std::env::current_exe().expect("cannot find the location of the test exe");
    assert_links_the_crt_statically(&exe);
}

#[test]
fn dynamic_crt_names_are_recognized() {
    for dll in [
        "vcruntime140.dll",
        "vcruntime140_1.dll",
        "msvcp140.dll",
        "ucrtbase.dll",
        "api-ms-win-crt-runtime-l1-1-0.dll",
    ] {
        assert!(is_dynamic_crt(dll), "{dll} is not recognized as a CRT");
    }
    for dll in [
        "kernel32.dll",
        "api-ms-win-core-synch-l1-2-0.dll",
        "msvcrt.dll",
    ] {
        assert!(
            !is_dynamic_crt(dll),
            "{dll} was wrongly recognized as a CRT"
        );
    }
}
