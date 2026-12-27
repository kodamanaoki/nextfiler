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

- **It runs in the packaging script.** The script is the only way a release zip is made
  ([release.md](release.md#2-release-procedure)), so a release cannot go around the check. It also
  pins the version of the tool (`$CargoDenyVersion` in `packaging/package_release.ps1`, the only
  place) and refuses another one.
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

Tools: cargo-deny, in the version that `packaging/package_release.ps1` pins (the gate; when it is
missing or differs, the script prints the install command). `cargo install --locked cargo-audit` gives
a second view of the same RustSec database and is optional.

## 2. Results of the audit (2026-11-23, 474 crates in `Cargo.lock`)

The rows marked #3501 were added on 2026-12-27; the rest was not audited again then.

### RustSec advisories

| Crate | Advisory | Kind | Reached? | Decision |
| --- | --- | --- | --- | --- |
| `url` 2.5.8 | RUSTSEC-2026-0592: stack overflow in `Url::origin()` on nested `blob:` URLs | vulnerability | Yes: `may_carry_token` (`google_drive_filesystem/reader.rs`) calls `origin()` on the `downloadUri` of a Google API response. A crash, and only the API endpoint can send such a URL | Fixed: updated to 2.5.9 (#3207) |
| `heapless` 0.9.3 (via `hadris-common`) | RUSTSEC-2026-0574 … 0582 | unsound (9) | Not analysed; the fix is a lock-only update | Fixed: updated to 0.9.4 (#3207) |
| `serde_json` 1.0.154 | RUSTSEC-2026-0649, RUSTSEC-2026-0650: `RawValue` from a `Map` skips validation; stack overflow while parsing a `Value` | vulnerability (2) | No: both need the `raw_value` feature, which nothing in the graph turns on | Fixed: updated to 1.0.157 (#3501) |
| `serde_json` 1.0.154 | RUSTSEC-2026-0659: undefined behavior for a map with `bool` keys | vulnerability | Not from our code: no map in `src/` has `bool` keys. The dependencies were not searched | Fixed: updated to 1.0.157 (#3501) |
| `p521` 0.14.0 (via `russh`, `ssh-key`) | RUSTSEC-2026-0662: nonce reuse when a prehash of 66 bytes or more is signed | vulnerability | No: `ssh-key` signs with `Signer::try_sign`, the ordinary P-521 / SHA-512 path | Fixed: updated to 0.14.1, with `ecdsa` 0.17.1 (#3501) |
| `chrono` 0.4.45 | RUSTSEC-2026-0543 | unmaintained | — | Accepted: `delharc` and `hadris` require it; the migration waits for them (#3126) |
| `basic-toml` 0.1.10 (via `i18n-config`) | RUSTSEC-2026-0374 | unmaintained | Build time only: the proc-macros `i18n-embed-fl` and `i18n-embed-impl` read our own `i18n.toml` through it. Not linked into the executable | Accepted |

No yanked crate (`serde`, `serde_core` and `serde_derive` 1.0.229 were yanked later; updated to 1.0.230, #3501).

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
| `liblzma-sys` 0.4.9 (via `liblzma`) | xz **5.8.4** (`xz/src/liblzma/api/lzma/version.h`) | CVE-2026-34743 (heap overflow in `lzma_index_append`) fixed in 5.8.3; CVE-2025-31115 (multithreaded decoder) fixed in 5.8.1; CVE-2020-22916 (disputed upstream) | Current upstream. The `parallel` feature is off, so the multithreaded coders (`*_mt.c`) are not compiled. Until #3208 this was `lzma-sys` 0.1.20 (via `xz2`) with xz 5.2.5 |
| `unrar_sys` 0.5.8 (via `unrar`) | UnRAR **7.01** (`vendor/unrar/version.hpp`, 2024-05) | CVE-2025-6218, CVE-2025-8088: path traversal in the Windows build of UnRAR's extraction, fixed in 7.12 / 7.13 | Not reached in UnRAR: `rar_provider` reads entries into memory with `header.read()` and builds the destination path itself; UnRAR's path handling is never used. Our own path building had the same class of bug, fixed in #3211: copying an entry named with `..` out of an archive wrote outside the destination, and a `C:` segment resolved against that drive; every name placed by a copy is now checked ([Source Security Review §5](security_review.md#5-untrusted-names)). `unrar_sys` 0.5.8 is the newest release |
| `zstd-sys` 2.2.0 | zstd 1.6.0 | none known | Current upstream |
| `aws-lc-sys` 0.47.0 (via `aws-lc-rs`; the TLS / SSH backend since #3353) | AWS-LC **5.12.0** (`aws-lc/include/openssl/base.h`, `AWSLC_VERSION_NUMBER_STRING`) | none in the RustSec database of 2026-12-05 (`cargo deny check advisories`) | No advisory against the crate; whether 5.12.0 is the newest AWS-LC was not checked. Its x86-64 assembly is assembled with `nasm` when it is on PATH; without it the crate's prebuilt objects are linked instead (`prebuilt-nasm`, turned on by rustls's `aws_lc_rs` feature) |
| `vswhom-sys`, `cc` | build-time helpers | — | Not in the executable |
| `libbz2-rs-sys` | Rust port of bzip2 | — | The C file is a test fixture |

## 3. SBOM

`gen_third_party_licenses --sbom` writes a CycloneDX 1.6 JSON SBOM from the same crate collection
(`collect_graph`) as `THIRD-PARTY-LICENSES.md`, and it is shipped in the zip as `SBOM.cdx.json`
(#3209). It needs no new tool, and the list of crates has one source.

- Each crate is a component with a `pkg:cargo` purl and its declared license expression
  (`acknowledgement: declared`; the old `/` spelling is rewritten to `OR`).
- The application itself is `metadata.component`, and the edges of the normal dependencies are
  `dependencies`.
- `metadata.timestamp` and the random `serialNumber` change at every generation.
- The crates and edges are those a build compiles: the walk of `cargo metadata` is narrowed to the
  packages and edges of `cargo tree --edges normal`, because the resolver of `cargo metadata` also
  reports crates that only a dev-dependency's features (or an unused weak feature) turn on — 11 of
  447 on 2026-11-28, none of them in the executable — and edges to optional dependencies whose
  feature is off (19). A line of `cargo tree` that cannot be read, or a compiled crate or edge
  missing from `cargo metadata`, fails the generation.
- The notice and the SBOM in a zip are for the target its executable was built for
  (`--target x86_64-pc-windows-msvc`, passed by `package_release.ps1` to the build and the generator; 377 crates for
  `x86_64-pc-windows-msvc`, which matched the normal dependencies a release build compiled). The
  license allowlist and the count in `THIRD-PARTY-NOTICES.md` use `--target all` (436), so a
  platform nobody builds today cannot bring in an unchecked license.
- Generation fails if a crate comes from a source other than crates.io.
- `tests/third_party_licenses_test.rs` checks that the SBOM has the same crates as the notice, that it is
  valid against the official schema, and that its references are consistent.

## 4. Re-running the audit

1. `cargo deny check advisories bans sources` — the gate.
2. For the vendored code, list the crates that ship C/C++ sources (`cargo metadata` and a walk of
   each package directory for `.c` / `.cpp` / `.h`) and read the version header of each vendored
   tree, then check those versions against the upstream advisories. RustSec does not cover them.
3. Update the tables above and `deny.toml` in the same PR.
