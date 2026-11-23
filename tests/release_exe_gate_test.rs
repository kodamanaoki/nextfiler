//! The release executable gate refuses what it is meant to refuse (#3242).
//!
//! `packaging/check_release_exe.ps1` runs on the exe that `package_release.ps1` just built and
//! stops the release when a hardening property is missing. It runs only at release time, so a
//! check that never fires would surface only after the exe was handed out. Here each check is
//! run against a copy of the debug `nextfiler.exe` with exactly one property broken in the bytes,
//! located by parsing the PE headers (not by searching for numbers), and must fail with its own
//! message; the intact copy must pass and report every check.
//!
//! The gate is a PowerShell script, so these tests need `pwsh` on `PATH` and fail (not skip) when
//! it is missing: a skipped gate test would look the same as a passing one.

#![cfg(target_arch = "x86_64")]

mod common;

use std::fs;
use std::ops::Range;
use std::path::PathBuf;
use std::process::Command;

/// A path that appears nowhere in the exe; the gate is told to treat it as a build-machine path.
const MARKER: &str = r"C:\nf3242-forbidden-marker";

const DYNAMIC_BASE: u16 = 0x0040;
const HIGH_ENTROPY_VA: u16 = 0x0020;
const NX_COMPAT: u16 = 0x0100;
const GUARD_CF: u16 = 0x4000;

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn put(bytes: &mut [u8], offset: usize, value: &[u8]) {
    bytes[offset..offset + value.len()].copy_from_slice(value);
}

/// The positions of a PE32+ image that the patches below need.
struct Pe {
    coff: usize,
    optional: usize,
    sections: usize,
    section_count: usize,
    data_directory: usize,
}

impl Pe {
    fn parse(bytes: &[u8]) -> Pe {
        let pe = u32_at(bytes, 0x3C) as usize;
        assert_eq!(&bytes[pe..pe + 4], b"PE\0\0", "no PE signature");
        let coff = pe + 4;
        let optional = coff + 20;
        assert_eq!(u16_at(bytes, optional), 0x20B, "not a PE32+");
        Pe {
            coff,
            optional,
            sections: optional + u16_at(bytes, coff + 16) as usize,
            section_count: u16_at(bytes, coff + 2) as usize,
            data_directory: optional + 112,
        }
    }

    fn rva_to_offset(&self, bytes: &[u8], rva: usize) -> usize {
        for i in 0..self.section_count {
            let header = self.sections + i * 40;
            let virtual_size = u32_at(bytes, header + 8) as usize;
            let virtual_address = u32_at(bytes, header + 12) as usize;
            let raw_size = u32_at(bytes, header + 16) as usize;
            let raw_pointer = u32_at(bytes, header + 20) as usize;
            if rva >= virtual_address && rva < virtual_address + virtual_size.max(raw_size) {
                return rva - virtual_address + raw_pointer;
            }
        }
        panic!("RVA {rva:#x} does not fall in any section");
    }

    /// The offset of data directory `index` (its RVA is there, its size 4 bytes after).
    fn directory_entry(&self, index: usize) -> usize {
        self.data_directory + index * 8
    }

    /// The file offset of the contents of data directory `index`; panics when it is empty.
    fn directory(&self, bytes: &[u8], index: usize) -> usize {
        let rva = u32_at(bytes, self.directory_entry(index)) as usize;
        assert_ne!(rva, 0, "data directory {index} is empty in the intact exe");
        self.rva_to_offset(bytes, rva)
    }

    fn load_config(&self, bytes: &[u8]) -> usize {
        self.directory(bytes, 10)
    }

    /// The file offset of the `Type` 20 (`EX_DLLCHARACTERISTICS`) debug directory entry.
    fn cet_entry(&self, bytes: &[u8]) -> usize {
        let debug = self.directory(bytes, 6);
        let size = u32_at(bytes, self.directory_entry(6) + 4) as usize;
        (debug..debug + size)
            .step_by(28)
            .find(|&entry| u32_at(bytes, entry + 12) == 20 && u32_at(bytes, entry + 16) >= 4)
            .expect("the intact exe has no EX_DLLCHARACTERISTICS debug entry")
    }

    /// The file offset of that entry's flags.
    fn cet_flags(&self, bytes: &[u8]) -> usize {
        u32_at(bytes, self.cet_entry(bytes) + 24) as usize
    }

    /// The file offsets and names of the import and delay-import DLL names.
    fn import_names(&self, bytes: &[u8]) -> Vec<(usize, String)> {
        let mut names = Vec::new();
        // (data directory, size of a descriptor, position of the name RVA in it)
        for (index, size, name_field) in [(1, 20, 12), (13, 32, 4)] {
            if u32_at(bytes, self.directory_entry(index)) == 0 {
                continue;
            }
            let mut descriptor = self.directory(bytes, index);
            loop {
                let name_rva = u32_at(bytes, descriptor + name_field) as usize;
                if name_rva == 0 {
                    break;
                }
                let start = self.rva_to_offset(bytes, name_rva);
                let len = bytes[start..].iter().position(|&b| b == 0).unwrap();
                let name = String::from_utf8_lossy(&bytes[start..start + len]).into_owned();
                names.push((start, name));
                descriptor += size;
            }
        }
        names
    }

    /// The file range of the `RT_MANIFEST` resource #1: type 24, name 1, first language.
    fn manifest(&self, bytes: &[u8]) -> Range<usize> {
        let root = self.directory(bytes, 2);
        // Entries of IMAGE_RESOURCE_DIRECTORY (16 bytes): named at 12, id at 14, then 8 bytes
        // each. The subdirectory offsets are relative to the resource root.
        let subdirectory = |directory: usize, id: u32| {
            let named = u16_at(bytes, directory + 12) as usize;
            let ids = u16_at(bytes, directory + 14) as usize;
            (named..named + ids)
                .map(|i| directory + 16 + i * 8)
                .find(|&entry| u32_at(bytes, entry) == id)
                .map(|entry| {
                    let target = u32_at(bytes, entry + 4);
                    assert_ne!(
                        target & 0x8000_0000,
                        0,
                        "resource id {id} is not a directory"
                    );
                    root + (target & 0x7FFF_FFFF) as usize
                })
                .unwrap_or_else(|| panic!("the resource directory has no id {id}"))
        };
        let names = subdirectory(root, 24);
        let languages = subdirectory(names, 1);
        let entry = root + u32_at(bytes, languages + 16 + 4) as usize;
        let start = self.rva_to_offset(bytes, u32_at(bytes, entry) as usize);
        start..start + u32_at(bytes, entry + 4) as usize
    }
}

/// Replaces every `from` inside `range` with `to` (same length); the original must contain it, so
/// the case is a real change.
fn replace_in(bytes: &mut [u8], range: Range<usize>, from: &[u8], to: &[u8]) {
    assert_eq!(from.len(), to.len());
    let mut found = 0;
    for start in range.start..range.end - from.len() {
        if &bytes[start..start + from.len()] == from {
            bytes[start..start + from.len()].copy_from_slice(to);
            found += 1;
        }
    }
    assert!(
        found > 0,
        "{} is not in the intact exe",
        String::from_utf8_lossy(from)
    );
}

fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// Removes the temporary directory of a case, also when the assertions panic.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Runs the gate on a copy of the debug exe patched by `patch`; returns whether it succeeded and
/// its stdout and stderr.
fn run_gate(case: &str, patch: impl FnOnce(&mut Vec<u8>)) -> (bool, String) {
    run_gate_with(case, MARKER, patch)
}

/// [`run_gate`] with `forbidden` as the build-machine path.
fn run_gate_with(case: &str, forbidden: &str, patch: impl FnOnce(&mut Vec<u8>)) -> (bool, String) {
    let original = fs::read(env!("CARGO_BIN_EXE_nextfiler")).expect("cannot read nextfiler.exe");
    // With every separator as `/`, in UTF-8: the marker must not be there before the patch.
    let normalized: Vec<u8> = original
        .iter()
        .map(|&b| if b == b'\\' { b'/' } else { b })
        .collect();
    let spelling = forbidden.replace('\\', "/");
    assert!(
        !normalized
            .windows(spelling.len())
            .any(|w| w.eq_ignore_ascii_case(spelling.as_bytes())),
        "the marker path {forbidden} is in the exe already"
    );
    let mut bytes = original;
    patch(&mut bytes);

    let dir =
        TempDir(std::env::temp_dir().join(format!("nf3242-gate-{}-{case}", std::process::id())));
    let _ = fs::remove_dir_all(&dir.0);
    fs::create_dir_all(&dir.0).unwrap();
    let exe = dir.0.join("nextfiler.exe");
    fs::write(&exe, &bytes).unwrap();

    let output = Command::new("pwsh")
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(common::repo_root().join("packaging/check_release_exe.ps1"))
        .arg("-ExePath")
        .arg(&exe)
        .arg("-ForbiddenPath")
        .arg(forbidden)
        .output()
        .expect("cannot run `pwsh`: PowerShell 7 must be on PATH for the release gate tests");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text)
}

/// The gate must refuse the broken copy, and with the message of the check that was broken.
fn assert_refused(case: &str, key_phrase: &str, patch: impl FnOnce(&mut Vec<u8>)) {
    assert_refused_with(case, MARKER, key_phrase, patch);
}

/// [`assert_refused`] with `forbidden` as the build-machine path.
fn assert_refused_with(
    case: &str,
    forbidden: &str,
    key_phrase: &str,
    patch: impl FnOnce(&mut Vec<u8>),
) {
    let (success, output) = run_gate_with(case, forbidden, patch);
    assert!(
        !success,
        "the gate accepted a broken exe ({case}):\n{output}"
    );
    // PowerShell's error view colors the message with ANSI escapes, wraps it at the console width
    // and prefixes each continuation line with `| `, so the phrase is looked for in the plain text
    // with the lines joined back together.
    let mut plain = String::with_capacity(output.len());
    let mut chars = output.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // CSI: ESC `[`, parameters, then one final byte in `@`..=`~`.
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) && c != '[' {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    let joined = plain
        .lines()
        .map(|line| line.trim().trim_start_matches('|').trim())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        joined.contains(key_phrase),
        "the gate refused ({case}) but not with `{key_phrase}`:\n{output}"
    );
}

fn clear_dll_characteristic(bytes: &mut [u8], flag: u16) {
    let at = Pe::parse(bytes).optional + 70;
    let flags = u16_at(bytes, at);
    assert_ne!(
        flags & flag,
        0,
        "the flag {flag:#x} is not set in the intact exe"
    );
    put(bytes, at, &(flags & !flag).to_le_bytes());
}

#[test]
fn the_gate_accepts_an_intact_executable() {
    let (success, output) = run_gate("intact", |_| {});
    assert!(success, "the gate refused the intact exe:\n{output}");
    for line in [
        "confirmed that the executable is x64",
        "confirmed that the C runtime is statically linked",
        "confirmed DYNAMIC_BASE, HIGH_ENTROPY_VA, NX_COMPAT and GUARD_CF",
        "confirmed an instrumented, non-empty CFG function table",
        "confirmed DependentLoadFlags 0x800",
        "confirmed CET_COMPAT",
        "confirmed that the manifest requests asInvoker",
        "confirmed that the executable holds none of the 1 build-machine paths",
    ] {
        assert!(
            output.contains(line),
            "the gate did not report `{line}`:\n{output}"
        );
    }
}

#[test]
fn the_gate_refuses_an_executable_without_aslr() {
    assert_refused("dynamic-base", "not marked DYNAMIC_BASE", |b| {
        clear_dll_characteristic(b, DYNAMIC_BASE)
    });
}

#[test]
fn the_gate_refuses_an_executable_without_high_entropy_aslr() {
    assert_refused("high-entropy", "not marked HIGH_ENTROPY_VA", |b| {
        clear_dll_characteristic(b, HIGH_ENTROPY_VA)
    });
}

#[test]
fn the_gate_refuses_an_executable_without_dep() {
    assert_refused("nx-compat", "not marked NX_COMPAT", |b| {
        clear_dll_characteristic(b, NX_COMPAT)
    });
}

#[test]
fn the_gate_refuses_an_executable_without_control_flow_guard() {
    assert_refused("guard-cf", "not marked GUARD_CF", |b| {
        clear_dll_characteristic(b, GUARD_CF)
    });
}

#[test]
fn the_gate_refuses_an_empty_cfg_function_table() {
    assert_refused("cfg-table", "empty CFG function table", |b| {
        let at = {
            let pe = Pe::parse(b);
            pe.load_config(b) + 0x88
        };
        assert_ne!(u64_at(b, at), 0, "the intact exe has no CFG functions");
        put(b, at, &0u64.to_le_bytes());
    });
}

#[test]
fn the_gate_refuses_guard_flags_without_a_function_table() {
    assert_refused(
        "guard-flags",
        "without an instrumented CFG function table",
        |b| {
            let at = {
                let pe = Pe::parse(b);
                pe.load_config(b) + 0x90
            };
            let flags = u32_at(b, at);
            assert_ne!(
                flags & 0x400,
                0,
                "the intact exe has no function table flag"
            );
            put(b, at, &(flags & !0x400).to_le_bytes());
        },
    );
}

#[test]
fn the_gate_refuses_an_executable_without_a_load_configuration() {
    assert_refused(
        "load-config-missing",
        "no load configuration directory",
        |b| {
            let at = Pe::parse(b).directory_entry(10);
            assert_ne!(u32_at(b, at), 0, "the intact exe has no load configuration");
            put(b, at, &[0; 8]);
        },
    );
}

#[test]
fn the_gate_refuses_an_executable_without_the_extended_characteristics_entry() {
    assert_refused(
        "cet-entry-missing",
        "no EX_DLLCHARACTERISTICS debug entry",
        |b| {
            let at = {
                let pe = Pe::parse(b);
                pe.cet_entry(b) + 12
            };
            // IMAGE_DEBUG_TYPE_UNKNOWN: the entry stays, but is no longer the one with the flags.
            put(b, at, &0u32.to_le_bytes());
        },
    );
}

#[test]
fn the_gate_refuses_an_executable_without_cet_compat() {
    assert_refused("cet", "not marked CET_COMPAT", |b| {
        let at = {
            let pe = Pe::parse(b);
            pe.cet_flags(b)
        };
        let flags = u32_at(b, at);
        assert_ne!(flags & 1, 0, "CET_COMPAT is not set in the intact exe");
        put(b, at, &(flags & !1).to_le_bytes());
    });
}

#[test]
fn the_gate_refuses_a_changed_dependent_load_flags() {
    assert_refused("dependent-load-flags", "DependentLoadFlags", |b| {
        let at = {
            let pe = Pe::parse(b);
            pe.load_config(b) + 0x4E
        };
        assert_eq!(u16_at(b, at), 0x800, "the intact exe has other flags");
        put(b, at, &0u16.to_le_bytes());
    });
}

#[test]
fn the_gate_refuses_an_executable_that_is_not_x64() {
    assert_refused("machine", "is not x64", |b| {
        let at = Pe::parse(b).coff;
        assert_eq!(u16_at(b, at), 0x8664, "the intact exe is not x64");
        put(b, at, &0xAA64u16.to_le_bytes());
    });
}

#[test]
fn the_gate_refuses_a_dynamically_linked_c_runtime() {
    assert_refused("dynamic-crt", "C runtime is linked dynamically", |b| {
        let pe = Pe::parse(b);
        // Any import other than kernel32 (which the gate needs to see) that has room for the
        // name; the case is the loader being asked for the UCRT.
        let (at, _) = pe
            .import_names(b)
            .into_iter()
            .find(|(_, name)| name.len() >= 12 && name != "kernel32.dll")
            .expect("the intact exe has no import DLL name of 12 characters or more");
        put(b, at, b"ucrtbase.dll");
    });
}

#[test]
fn the_gate_refuses_a_manifest_without_a_requested_execution_level() {
    assert_refused(
        "manifest-renamed",
        "exactly one requestedExecutionLevel",
        |b| {
            let range = Pe::parse(b).manifest(b);
            replace_in(
                b,
                range,
                b"requestedExecutionLevel",
                b"requestedExecutionLevex",
            );
        },
    );
}

#[test]
fn the_gate_refuses_a_manifest_that_asks_for_ui_access() {
    assert_refused("manifest-ui-access", "uiAccess='true'", |b| {
        let range = Pe::parse(b).manifest(b);
        replace_in(b, range, br#"uiAccess="false""#, br#"uiAccess="true" "#);
    });
}

#[test]
fn the_gate_refuses_a_manifest_that_is_not_as_invoker() {
    assert_refused("manifest-level", r#"is not level="asInvoker""#, |b| {
        let range = Pe::parse(b).manifest(b);
        replace_in(b, range, br#"level="asInvoker""#, br#"level="asInvokex""#);
    });
}

#[test]
fn the_gate_refuses_a_requested_execution_level_outside_requested_privileges() {
    assert_refused(
        "manifest-ancestors",
        "not assembly/trustInfo/security/requestedPrivileges",
        |b| {
            let range = Pe::parse(b).manifest(b);
            replace_in(b, range, b"requestedPrivileges", b"requestedPrivilegex");
        },
    );
}

#[test]
fn the_gate_refuses_a_trust_info_in_another_namespace() {
    assert_refused("manifest-namespace", "not asm.v3/asm.v2", |b| {
        let range = Pe::parse(b).manifest(b);
        replace_in(
            b,
            range,
            b"urn:schemas-microsoft-com:asm.v3",
            b"urn:schemas-microsoft-com:asm.v4",
        );
    });
}

#[test]
fn the_gate_refuses_an_executable_without_a_manifest() {
    assert_refused("manifest-missing", "has no embedded manifest", |b| {
        let at = Pe::parse(b).directory_entry(2);
        assert_ne!(u32_at(b, at), 0, "the intact exe has no resources");
        put(b, at, &[0; 8]);
    });
}

/// Appends `tail` to the exe after padding it to an even or odd length, so that a UTF-16 string
/// starts at the wanted alignment.
fn append_aligned(bytes: &mut Vec<u8>, tail: &[u8], odd: bool) {
    if (bytes.len() % 2 == 1) != odd {
        bytes.push(0);
    }
    bytes.extend_from_slice(tail);
}

#[test]
fn the_gate_refuses_a_build_machine_path_as_ascii() {
    assert_refused("path-ascii", "build-machine path", |b| {
        append_aligned(b, MARKER.as_bytes(), false)
    });
}

#[test]
fn the_gate_refuses_a_build_machine_path_as_utf16_at_an_even_offset() {
    assert_refused("path-utf16-even", "build-machine path", |b| {
        append_aligned(b, &utf16le(MARKER), false)
    });
}

#[test]
fn the_gate_refuses_a_build_machine_path_as_utf16_at_an_odd_offset() {
    assert_refused("path-utf16-odd", "build-machine path", |b| {
        append_aligned(b, &utf16le(MARKER), true)
    });
}

#[test]
fn the_gate_refuses_a_build_machine_path_with_forward_slashes() {
    assert_refused("path-slashes", "build-machine path", |b| {
        append_aligned(b, MARKER.replace('\\', "/").as_bytes(), false)
    });
}

/// rustc joins path components with either separator (`...msvc\lib/rustlib/src/rust\library`),
/// so a spelling that mixes them must match the forbidden path too (PR#3256 review).
#[test]
fn the_gate_refuses_a_build_machine_path_with_mixed_separators() {
    assert_refused_with(
        "path-mixed",
        r"C:\nf3242\mixed\separator\marker",
        "build-machine path",
        |b| append_aligned(b, br"C:\nf3242/mixed\separator/marker", false),
    );
}

/// A profile such as `C:\Users\開発者` stays in Rust strings as UTF-8, which a byte-per-character
/// reading cannot match (PR#3256 review).
#[test]
fn the_gate_refuses_a_non_ascii_build_machine_path_as_utf8() {
    const NON_ASCII: &str = r"C:\Users\開発者-nf3242";
    assert_refused_with("path-utf8", NON_ASCII, "build-machine path", |b| {
        append_aligned(b, NON_ASCII.as_bytes(), false)
    });
}

/// The same path as UTF-16, the form the C `__FILE__` of xz takes (#3239).
#[test]
fn the_gate_refuses_a_non_ascii_build_machine_path_as_utf16() {
    const NON_ASCII: &str = r"C:\Users\開発者-nf3242";
    assert_refused_with(
        "path-utf16-non-ascii",
        NON_ASCII,
        "build-machine path",
        |b| append_aligned(b, &utf16le(NON_ASCII), true),
    );
}
