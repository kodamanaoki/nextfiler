# Supply-Chain Audit

How the dependencies are checked for known vulnerabilities, where that check runs, and what the
last audit found (#3203). The policy itself is [`deny.toml`](../../../deny.toml) at the root of
the repository; this page holds the reasons behind it.

## 1. The gate

`packaging/package_release.ps1` runs

```powershell
cargo deny check advisories bans sources
```

before it assembles the release zip, and stops the release on a failure.

| Check | What fails | What only warns |
| --- | --- | --- |
| `advisories` | A RustSec vulnerability, an unsound or unmaintained notice (direct or transitive), a yanked crate — unless `deny.toml` accepts it in `ignore` with a reason | — |
| `bans` | A wildcard version requirement | Duplicate versions of a crate |
| `sources` | A git dependency or a registry other than crates.io | — |

Decisions:

- **It runs in the packaging script, not in a workflow.** The same script makes the zip in
  GitHub Actions (`release.yml`) and in the manual release ([release.md §6](release.md#6-manual-release-procedure-when-github-actions-is-unavailable)),
  so both routes are stopped by the same check. `release.yml` only installs the tool (with a pinned
  version).
- **The script builds what it packs.** After the gate it runs `cargo build --release --locked`
  itself and packs only that build's output, at the paths Cargo reports for it
  (`--message-format=json`). The exe attached on its own is copied from the same build next to the
  zip, and both are uploaded from there. Packing an executable that was already in
  `target\release` — or looking there when `CARGO_TARGET_DIR` / `build.target-dir` sends the
  output elsewhere — would let a binary built from an older `Cargo.lock` ship behind a gate that
  passed on the new one (PR#3210 review).
- **It does not run in the per-PR CI.** An advisory is published on a day of its own; checking at
  every PR would turn unrelated PRs red that day. The release is where a known vulnerability must
  not get through. [release.md Step 1](release.md#step-1-pre-checks) runs the same command before the
  version PR, so a failure is found early enough to fix in its own Issue.
- **There is no switch to skip it.** An advisory that has to ship anyway is accepted in
  `deny.toml` with a reason and the Issue that decided it. That entry is the record.
- **Licenses are not checked by cargo-deny.** The allow list is `PERMISSIVE_LICENSES` in
  `src/third_party_licenses.rs`, and its tests are part of the full CI. A second list in
  `deny.toml` could drift from the first.
- **The audited targets are `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc`.** Crates that
  only build elsewhere are not in the release.

Tools: `cargo install --locked cargo-deny --version 0.22.0` (the version pinned in `release.yml`; keep the two in step) (the gate). `cargo install --locked cargo-audit` gives
a second view of the same RustSec database and is optional.

## 2. Results of the audit (2026-11-23, 474 crates in `Cargo.lock`)

### RustSec advisories

| Crate | Advisory | Kind | Reached? | Decision |
| --- | --- | --- | --- | --- |
| `url` 2.5.8 | RUSTSEC-2026-0592: stack overflow in `Url::origin()` on nested `blob:` URLs | vulnerability | Yes: `may_carry_token` (`google_drive_filesystem/reader.rs`) calls `origin()` on the `downloadUri` of a Google API response. A crash, and only the API endpoint can send such a URL | Fixed: updated to 2.5.9 (#3207) |
| `heapless` 0.9.3 (via `hadris-common`) | RUSTSEC-2026-0574 … 0582 | unsound (9) | Not analysed; the fix is a lock-only update | Fixed: updated to 0.9.4 (#3207) |
| `chrono` 0.4.45 | RUSTSEC-2026-0543 | unmaintained | — | Accepted: `delharc` and `hadris` require it; the migration waits for them (#3126) |
| `basic-toml` 0.1.10 (via `i18n-config`) | RUSTSEC-2026-0374 | unmaintained | Build time only: the proc-macros `i18n-embed-fl` and `i18n-embed-impl` read our own `i18n.toml` through it. Not linked into the executable | Accepted |

No yanked crate.

### Bans and sources

- No git dependency and no registry other than crates.io.
- In the Windows release graph, eight crates are present in two versions (`getrandom`,
  `hashbrown`, `miniz_oxide`, `syn`, `thiserror`, `thiserror-impl`, `toml`, `windows-sys`). They
  come from upstream crates on different major versions and are left as warnings.

### Vendored C/C++ code

`cargo metadata` shows crate versions, not the C code that `-sys` crates compile in. These are
the crates in the release graph that ship C/C++ sources, with the upstream version found in the
vendored tree:

| Crate | Upstream | Known CVEs | Assessment |
| --- | --- | --- | --- |
| `lzma-sys` 0.1.20 (via `xz2`) | xz **5.2.5** (`xz-5.2/src/liblzma/api/lzma/version.h`) | CVE-2026-34743 (heap overflow in `lzma_index_append`, before 5.8.3); CVE-2025-31115 (multithreaded decoder, 5.3.3alpha–5.8.0); CVE-2020-22916 (disputed upstream) | Not reached: every decode goes through `XzDecoder` → `lzma_stream_decoder`, which uses `lzma_index_hash_*`; `lzma_index_append` is only called by the encoder on our own data. 5.2.5 has no multithreaded decoder. Upstream is six years behind → #3208 |
| `unrar_sys` 0.5.8 (via `unrar`) | UnRAR **7.01** (`vendor/unrar/version.hpp`, 2024-05) | CVE-2025-6218, CVE-2025-8088: path traversal in the Windows build of UnRAR's extraction, fixed in 7.12 / 7.13 | Not reached in UnRAR: `rar_provider` reads entries into memory with `header.read()` and builds the destination path itself; UnRAR's path handling is never used. Our own path building had the same class of bug, fixed in #3211: copying an entry named with `..` out of an archive wrote outside the destination, and a `C:` segment resolved against that drive; every name placed by a copy is now checked ([Source Security Review §5](security_review.md#5-untrusted-names)). `unrar_sys` 0.5.8 is the newest release |
| `zstd-sys` 2.1.3 | zstd 1.5.7 | none known | Current upstream |
| `ring` 0.17.14 | BoringSSL-derived | RUSTSEC-2025-0009 fixed in 0.17.12 | Current |
| `vswhom-sys`, `cc` | build-time helpers | — | Not in the executable |
| `libbz2-rs-sys` | Rust port of bzip2 | — | The C file is a test fixture |

## 3. SBOM

A CycloneDX SBOM will be generated by `gen_third_party_licenses` from the same crate collection
as `THIRD-PARTY-LICENSES.md` and shipped inside the zip (#3209). It needs neither GitHub Actions
nor a new tool, and the list of crates has one source.

## 4. Re-running the audit

1. `cargo deny check advisories bans sources` — the gate.
2. For the vendored code, list the crates that ship C/C++ sources (`cargo metadata` and a walk of
   each package directory for `.c` / `.cpp` / `.h`) and read the version header of each vendored
   tree, then check those versions against the upstream advisories. RustSec does not cover them.
3. Update the tables above and `deny.toml` in the same PR.
