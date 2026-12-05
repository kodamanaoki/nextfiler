# Release Binary Hardening

What the release executable does to resist exploitation, what is deliberately not done, and how
the distributed files are protected against corruption (#3204, part of #3205). It complements
the source review in [Source Security Review](security_review.md) and the dependency audit in
[Supply-Chain Audit](supply_chain.md): those look at what the code does, this page looks at what
the built binary and the zip carry.

Measured on 2026-11-23: the published v0.1.1 `nextfiler.exe`, and a `cargo build --release` of
`main` plus the changes of #3204.

## 1. Summary (2026-11-23)

| Mitigation | v0.1.1 | now (after #3204) | Where it is set | Notes |
| --- | --- | --- | --- | --- |
| ASLR (`DYNAMIC_BASE`) | on | on | linker default | Pinned by `tests/binary_hardening_test.rs` |
| High-entropy ASLR (`HIGH_ENTROPY_VA`) | on | on | linker default | Pinned by the same test |
| DEP (`NX_COMPAT`) | on | on | linker default | Pinned by the same test |
| Control Flow Guard | off | on | `.cargo/config.toml` | `GUARD_CF` set, 9,646 functions in the table; std is not instrumented (accepted) |
| CET shadow stack | not compatible | compatible (x86-64) | `.cargo/config.toml` | Compatibility mode; `UserShadowStack: ON` on a CPU with CET |
| `/GS` | C/C++ code only | C/C++ code only | `cc` default | Rust has no stable stack protector (accepted) |
| `DependentLoadFlags` | 0 | 0x800 | `build.rs` (#3216) | See section 2 |
| Build-machine paths | 492 occurrences | 0 (#3239) | `packaging/package_release.ps1` | `--remap-path-prefix` for CARGO_HOME and rust-src |
| PDB | not shipped | not shipped | packaging | CodeView path is the file name `nextfiler.pdb` only |
| Manifest execution level | not declared | `asInvoker` (#3240) | `nextfiler.exe.manifest` | No effect on x64; pinned by `tests/app_manifest_test.rs` |
| Signing | unsigned | unsigned | #3241 | Decision: not now |
| Checksums | GitHub digest | GitHub digest | GitHub | No separate file (decision) |
| Zip contents | 13 files | 13 files | `packaging/contents.txt` | Matches the list; nothing extra |
| Release gate | none | all of the above (#3242) | `packaging/check_release_exe.ps1` | Refuses to pack; see section 6 |

## 2. Mitigations

**ASLR, high-entropy ASLR, DEP.** `llvm-readobj` shows `DYNAMIC_BASE`, `HIGH_ENTROPY_VA` and
`NX_COMPAT` in `DllCharacteristics` of both builds. They are the MSVC linker's defaults, so
nothing sets them; the test below is what notices if that ever changes.

**Control Flow Guard.** v0.1.1 had no CFG: `GuardFlags` was 0x100 (`CF_INSTRUMENTED`), which comes
from a stub in the CRT, with no `GUARD_CF` bit in `DllCharacteristics` and no function table.
`.cargo/config.toml` now adds `-C control-flow-guard` to the rustflags and
`CFLAGS_x86_64_pc_windows_msvc` / `CXXFLAGS_x86_64_pc_windows_msvc` = `/guard:cf` to `[env]`,
which `cc` passes to the C/C++ of the `-sys` crates. A trial build has `GUARD_CF` and 9,646
functions, and `Get-ProcessMitigation` on the running process shows `Cfg: ON`. `cc` joins the
target-specific variables with a plain `CFLAGS` / `CXXFLAGS`, so a releaser's own flags add to
`/guard:cf`; only a value of the same target-specific name in the environment replaces it. They
are x86-64 only because the release is x64 only and the flag has not been measured with the ARM64
C build (aws-lc-sys needs `clang-cl` there, #401). `aws-lc-sys`'s C is compiled through `cc` too,
and was measured to carry `/guard:cf`: its objects have the CFG section `.gfids$y` (#3353).

**CFG in std (accepted).** The standard library is precompiled without CFG instrumentation; only
`-Z build-std` (nightly) would change that. Indirect calls inside std stay unchecked.

**CET shadow stack.** `-C link-arg=/CETCOMPAT`, x86-64 only (ARM64 has no CET), sets
`IMAGE_DLLCHARACTERISTICS_EX_CET_COMPAT`. On an Intel Core Ultra 7 265K the running process shows
`UserShadowStack: ON` with strict mode off, which is the compatibility mode: a DLL loaded into the
process that is not CET-compatible (a shell extension or thumbnail provider from another vendor)
is tolerated instead of ending the process. The app started and worked.

**`/GS` (accepted).** Only the C/C++ part has stack cookies (`cc` default). Rust has no
stack protector on stable (`-Z stack-protector` is nightly). In safe Rust the bounds checks do
that job.

**DLL search order.** `DependentLoadFlags` was 0 in v0.1.1 and is 0x800 on `main` (#3216, see
`build.rs` and `tests/dll_search_order_test.rs`).

**What the test pins.** `tests/binary_hardening_test.rs` reads the PE headers of the debug
`nextfiler.exe` and of the test's own exe (the flags apply to both with the same value) and
requires ASLR, high-entropy ASLR, DEP, `GUARD_CF` with a function table, and, on x86-64, the CET
compatibility bit. The image cannot show whether the C/C++ objects were compiled with
`/guard:cf` (the linker marks the image `GUARD_CF` either way), so the test also reads the `[env]`
values the build saw (`option_env!`). It fails if a flag is dropped, and also if the environment variable
`RUSTFLAGS` / `CARGO_ENCODED_RUSTFLAGS` replaces the configured rustflags. It does not look at the
release exe: the packaging gate does (section 6).

**Build-machine paths.** The v0.1.1 exe holds `C:\Users\<user>\.cargo\registry\src\...` and
`...\.rustup\toolchains\...\lib\rustlib\src\rust\...` in 492 places (the repository's own sources
are relative). That release was built locally: the GitHub Actions release workflow that existed
then failed in 3 seconds (Actions billing). The workflow was removed in #3264.

Since #3239 the packaging script remaps them: `cargo build --config` adds
`--remap-path-prefix=<CARGO_HOME>=/cargo` and
`--remap-path-prefix=<sysroot>\lib\rustlib\src\rust=/rustc/<commit-hash>` (the spelling the
precompiled std already uses) to a `target.'cfg(windows)'` rustflags table. Cargo joins the
rustflags of every matching `target` table, so `+crt-static`, CFG and CET from
`.cargo/config.toml` stay; putting the flags in `RUSTFLAGS` would have replaced them. The table is
written to a temporary `.toml` file whose path goes to `--config`, so no quoting has to survive
PowerShell's native argument passing. The sysroot is read from `RUSTC` / `CARGO_BUILD_RUSTC` when
set, else from the `rustc` on PATH. The script stops before building when `RUSTFLAGS` or
`CARGO_ENCODED_RUSTFLAGS` is set (Cargo would ignore the remap, and an inherited `+crt-static`
would still pass the CRT check), and after building when the exe still contains the CARGO_HOME
path, the sysroot or any `lib\rustlib\src\rust` path (a `build.rustc` in a Cargo config file,
which stable Cargo cannot report, picks another toolchain).

The C/C++ code of the `-sys` crates is out of rustc's reach: xz's `assert` in the former `lzma-sys`
embedded `__FILE__` as a UTF-16 string, `<CARGO_HOME>\registry\src\...\lzma_common.h` and
`...\index.h` (the trial in #3204 counted ASCII only and missed them). Its successor `liblzma-sys`
(#3208) defines `NDEBUG` in release builds: a plain `cargo build --release` exe had 0 UTF-16
`registry\src` strings, against 2 in the `lzma-sys` exe with the same scan (2026-11-28). The trim
stays, so that a C dependency with an `assert` is covered too. The script appends MSVC's
`/d1trimfile:<CARGO_HOME>\` to `CFLAGS` / `CXXFLAGS` for its build (`cc` joins them with the
target-specific `/guard:cf`), which leaves `registry\src\...`. `aws-lc-sys` (#3353) hands its
sources to the compiler by their 8.3 short path, so its `__FILE__` strings start with the short
form of CARGO_HOME (`...\CARGO~1\registry\...`; measured: 32 of them in a release exe trimmed by
the long form only). The script therefore adds a second `/d1trimfile` for the short form (the
switch can be given more than once; measured: 0 left), and hands the short forms of CARGO_HOME
and of the profile to the exe check, since a long user name is shortened too. The switch is undocumented but
long-lived; if a toolset dropped it, the check of the exe stops the release. Under
`CC_SHELL_ESCAPED_FLAGS` (inherited, or turned on by the script for a CARGO_HOME with a space) the
flag is single-quoted, since `cc` then reads a bare `\` as an escape; the script turns it on only
when the releaser's own `CFLAGS` / `CXXFLAGS` are empty, and refuses otherwise. Measured on
2026-11-23 with the exe the script produced: 0 occurrences of the CARGO_HOME path, the sysroot
and `%USERPROFILE%` (ASCII and UTF-16); the two remaining hits of the user name are the public
repository URL. The control, a plain `cargo build --release` of `main` (2026-11-09) scanned the
same way, had 2,120. Only the script's build is remapped: a plain `cargo build --release` still
embeds the paths.

**PDB.** None is shipped. The CodeView entry carries only `nextfiler.pdb`, not a full path.

**Manifest.** v0.1.1 has no `trustInfo` / `requestedExecutionLevel`. On x64 neither installer
detection nor UAC virtualization applies, so there is no effect; #3240 declares `asInvoker` with
`uiAccess="false"`, and `tests/app_manifest_test.rs` reads it back from the embedded
`RT_MANIFEST` resource of the built exe.

## 3. Signing and SmartScreen

The exe is unsigned (`Get-AuthenticodeSignature` reports `NotSigned`). Decision: do not sign for
now. A paid certificate or Azure Trusted Signing costs money and needs identity verification, and
releases are built by hand. The application to the SignPath Foundation (free signing for open
source) was postponed on 2026-11-28: it needs releases built by a GitHub workflow, every bundled
component under an OSI-approved license, and some project reputation; #3241 records the blockers
and the documents to update once releases are signed. The SmartScreen and Smart App Control
explanations in [Installation and launch](../../user/installation.md) ("Launching"), the note on the
unsigned executable in the [README](../../../README.md) ("Getting NextFiler", #3231; since #3311 it
covers Smart App Control too and points to "Launching" of the installation guide, and to "Getting
NextFiler" for the SHA-256 check), and the same note
in the zip's README (`packaging/README.dist.md`, "Quick start" step 2, #3316) stay as they are; when
the exe is signed, all three are updated.

## 4. Checksums

GitHub computes and shows a SHA-256 digest for every release asset (`gh release view --json
assets` lists it as `digest` = `sha256:...`; confirmed on v0.1.1). Decision: no separate
`SHA256SUMS` file; the digest is used, and the user-facing way to compare it is documented in
`docs/user/installation.md` and in [Release Procedure](release.md) section 4. Limit: the value
lives on the same server as the file, so it detects corruption and mix-ups, not a compromised
distribution point. That is the job of signing (#3241).

## 5. Contents of the zip

The v0.1.1 zip has 13 entries and matches `packaging/contents.txt`. It holds no debug artifact,
configuration file, credential or test fixture. The `nextfiler.exe` in the zip and the one
attached on its own are byte-identical.

## 6. The release gate

The tests above read the debug build; the exe that is handed out comes from a different command
line (`--release`, the `--config` remap of #3239), and a `RUSTFLAGS` or a Cargo config change can
drop a mitigation from it without a build error. So `packaging/package_release.ps1` runs
`packaging/check_release_exe.ps1` on the exe of its own build, after building and before packing,
and makes no zip when any check fails (#3242). In order, the gate requires:

1. x64 (COFF `Machine` 0x8664) and a statically linked C runtime (no CRT DLL among the imports and
   delay imports);
2. `DYNAMIC_BASE`, `HIGH_ENTROPY_VA`, `NX_COMPAT` and `GUARD_CF` in `DllCharacteristics`;
3. `GuardFlags` with an instrumented function table, and `GuardCFFunctionCount` > 0;
4. `DependentLoadFlags` 0x800;
5. `CET_COMPAT` in the `EX_DLLCHARACTERISTICS` debug entry;
6. exactly one `requestedExecutionLevel` in `RT_MANIFEST` #1, in
   `assembly/trustInfo/security/requestedPrivileges` with the asm.v1 / asm.v3 (or v2) namespaces,
   `level="asInvoker"` and no `uiAccess` other than `false`;
7. none of the CARGO_HOME path, the sysroot, any `lib\rustlib\src\rust` path or `%USERPROFILE%`,
   in UTF-8, Latin-1 or UTF-16LE (both alignments), ignoring case, with every
   separator made `/` on both sides, so a spelling that mixes `\` and `/` still matches.

`tests/release_exe_gate_test.rs` runs the gate on copies of the debug exe with one property
broken in the bytes (a flag cleared, the CFG count zeroed, `DependentLoadFlags` zeroed, the
manifest renamed, `uiAccess="true"`, the resource directory removed, a path appended as ASCII,
UTF-8 with non-ASCII characters, UTF-16 and with mixed separators) and requires each to be refused with that check's message, and the intact copy to pass.

At the end the script prints the SHA-256 of the zip and of the standalone exe and, for a release,
records them next to the files. `packaging/publish_release.ps1` compares them with the assets it
downloads back from the draft before it publishes ([Release Procedure](release.md) section 2).

## 7. Follow-ups

- #3241: signing through the SignPath Foundation, postponed on 2026-11-28 (section 3); it waits
  for a release workflow, the decision on UnRAR and some project reputation.

The v0.1.0 and v0.1.1 GitHub Releases were deleted in #3204 because of the embedded paths; the
tags remain.

## 8. Re-measuring

1. Headers of the image:

   ```powershell
   llvm-readobj --file-headers --coff-load-config --coff-debug-directory <exe>
   ```

   Look at `DllCharacteristics` (`DYNAMIC_BASE`, `HIGH_ENTROPY_VA`, `NX_COMPAT`, `GUARD_CF`),
   `GuardFlags` and `GuardCFFunctionCount` (non-zero), `DependentLoadFlags` (0x800) and
   `ExtendedDLLCharacteristics` (`CET_COMPAT`).
2. A running process: `Get-ProcessMitigation -Id <pid>`; read `UserShadowStack` and `Cfg`.
3. Build-machine paths: search the exe for the CARGO_HOME path, the sysroot path
   (`rustc --print sysroot`) and the user profile path, in ASCII and UTF-16, in the exe that
   `packaging/package_release.ps1` produced; the count must be 0 (#3239).
4. Signature: `Get-AuthenticodeSignature <exe>`.
