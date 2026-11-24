# Pre-publication Checklist

A summary of the items we checked before making this repository public, and the rationale for what
we **decided deliberately not to do** (#1509 / #1511). Even after publication, come back here
when you add a dependency or cut a release.

---

## Items to check before publication

| Aspect | What to check | Enforced by machine? |
| --- | --- | --- |
| Credentials | There are no API keys, tokens or passwords in the tree or the history | [gitleaks](#machine-scan-gitleaks) |
| Personal values | No file, and no file name, contains a value that points to an individual | `tests/publishing_test.rs`, [with the values supplied](#personal-values) |
| License | `Cargo.toml` / `LICENSE` / `README.md` are consistent | `tests/publishing_test.rs` |
| Bundled files | The notices for dependencies with their own terms are in [THIRD-PARTY-NOTICES.md](../../../THIRD-PARTY-NOTICES.md) | ✕ (check by hand when you add a dependency) |
| Bundled files | The copyright notice of each crate goes into the release zip | `tests/third_party_licenses_test.rs` |
| Dependencies | No known vulnerability, unsound or unmaintained crate, yanked crate or non-crates.io source ships unless `deny.toml` accepts it with a reason ([Supply-Chain Audit](supply_chain.md)) | `cargo deny check` in `packaging/package_release.ps1` |
| Source | Each threat area (credentials, transport identity, OAuth, untrusted names, process launch, IPC, DLL loading, MOTW, `unsafe`/FFI, config parsing) has a recorded verdict, every finding has its own Issue ([Source Security Review](security_review.md)), and **every finding is fixed or accepted with a recorded reason before the switch to public** (the condition of the tracking Issue #3205; filing alone does not satisfy it) | ✕ (check the findings listed in §1 of the review; re-run the review when an area gains an entry point) |
| Distribution | Developer documents are not mixed into the zip | `tests/release_package_test.rs` and the listing at packaging time |
| Settings file | A `config.toml` with real data is not tracked (already in `.gitignore`) | ✕ |

**"Fixing the places the Issue named is not the end."** When #1511 was filed, there were 20 places that point to an individual,
but the Issue body listed only 11. The rest were the same values copied into other files, and
as long as you recount by eye, the same omission happens. That is why the check is given the values themselves — from outside the repository.

## Personal values

`no_personal_identifiers_remain_in_the_tree` in `tests/publishing_test.rs` searches every file that
goes into the repository, and its path, for values that must not be published. **The current tree
holds no part of them** (#3266): not the values, not fragments or hashes of them (they are short
enough to be found by brute force), not the longer words that may contain them, and not what they
stand for. It holds only the number of entries, `EXPECTED_ENTRIES`.

**Where the values are.** `%USERPROFILE%\.nextfiler-dev\publishing-values.toml`, or the absolute
path in the environment variable `NEXTFILER_PUBLISHING_VALUES`. A file inside a Git checkout is
refused. The file is not backed up by anything; its owner keeps a copy. The format, with made-up values:

```toml
[[entry]]
id = 1                                   # the position of the entry, from 1
value = "quuxel"                         # 4 or more visible ASCII characters; case is ignored
allowed_within = ["quuxelberg-public", "quuxelberg"] # longer words that may contain it, longest first; [] if none
```

Every permitted word must occur in the tree; remove it when its use is gone. To add an entry, add it
to the file and raise `EXPECTED_ENTRIES` in the same change.

**How to run it.**

```bash
cargo test --test publishing_test -- --include-ignored
```

It reads the files of the working tree, not the commits. Before a push, run it on the commit to be
pushed: everything committed, `git status --porcelain` empty, and no file marked assume-unchanged or
skip-worktree. Every commit of the branch is published by the push, so a value found in an earlier
unpushed commit is taken out of that commit (amend or rebase); a later commit that removes it is
not enough.

It is a required step before a push (by the maintainer) and before a release, and
`packaging/package_release.ps1 -Version` runs it with no way to skip it (a trial build does not need
the values). It fails when the file is missing, unreadable, empty or malformed, or when the number
of entries differs. A failure names only the file, the line and the number of the entry.

**Without the values**, plain `cargo test` works and lists the scan as `ignored` with the reason, so
it can be seen that it did not run. The logic of the scan is tested with made-up values in any case.

**Limits.** An entry that was lost is noticed, but a value that was *changed* to another valid one in
the file is not, unless a permitted word stops matching: the repository cannot hold anything to
compare it with. The scan also finds a value only as plain text (ignoring ASCII case), not split or
encoded, and it does not read the contents of binary files under the places listed in
`BINARY_PLACES` (`tests/common/mod.rs`), commit messages, tags or authors.

## What to do right after switching to public

| Aspect | What to do | Enforced by machine? |
| --- | --- | --- |
| Reporting channel | In the repository's Settings › Code security, enable "Private vulnerability reporting". It is the reporting route that [SECURITY.md](../../../SECURITY.md) points to, and if it stays disabled, no report button appears on the Security tab (it cannot be enabled on a private repository) | ✕ (by hand) |

---

## Rationale for deciding not to rewrite the history

**We do not rewrite the past commit history** (decided 2026-08-11).

- We scanned all 1,139 commits at the time of the decision, and no API keys, tokens or real credentials were detected.
  `AKIA…` is a sample value that AWS uses in its official documentation (`AKIAEXAMPLE` /
  `AKIAIOSFODNN7EXAMPLE`), and a `config.toml` with real data has never been tracked.
  On 2026-08-23 we backed this up mechanically with [gitleaks](#machine-scan-gitleaks) and reached the same conclusion.
- The only remaining issues were the personal email address (author) and local paths.
- Rewriting would change the SHA of every commit and break every commit reference left in existing PRs / Issues.
  **What we would break is large compared with what we would gain.**

---

## What we decided to leave

| What is left | Reason |
| --- | --- |
| `kodamanaoki/nextfiler` | The destination of the update check (#803). It is used in `src/infrastructure/github_release_source.rs` / `src/application/update_check_service.rs` / [Settings and configuration](../specs/operations/configuration.md) / [Release procedure](release.md), and also for the repository URL in the About dialog (`REPOSITORY_URL` in `src/presentation/dialogs/about_dialog.rs`) and for `repository` in `Cargo.toml`. **Required by the implementation** |
| `AKIAEXAMPLE` / `AKIAIOSFODNN7EXAMPLE` | Sample access key IDs that AWS uses in its official documentation. They do not exist |
| Stray work files left in the history | `check_err.txt` (empty), `test_config_cmd.toml`, `build.bat`, `.agent/`. None of them contains secrets, and removing them would require rewriting the history |
| Personal email address (author in the history) | 749 commits (as of 2026-08-23). The cost of rewriting is the same as above |

---

## Commit author

`git config user.email` is already a GitHub noreply address. Even so,
**the author of commits since 2026-04 is a personal email address** — because the squash merge is
done on the GitHub side, what goes into the author is **the public email address of the GitHub account, not the
local setting**.

To make future commits use the noreply address, enable
**Keep my email addresses private** under Settings → Emails on github.com (it cannot be changed on the repository side).

---

## What to look at when you add a dependency

After a `cargo add`, check the licenses that the dependency pulls in.

```bash
cargo metadata --format-version 1
```

- **Check that no GPL / LGPL / AGPL has been added.** They come in transitively, so looking only at direct dependencies is not enough.
  At the time of #1511, the GPL-3.0 `noalloc` sat **two levels below an MIT crate**, and it was
  incompatible with a binary distributed under MIT (#1837. Upstream replaced it with `heapless` in `hadris-common 2.1.0`,
  and we resolved it by raising `hadris-iso` to version 2).
  **`tests/publishing_test.rs` enforces this by machine** — it counts the whole reachable set of normal dependencies
  from `cargo metadata`, and goes red if any crate cannot be satisfied by permissive licenses alone.
  Those where an `OR` lets you choose the permissive side (such as `self_cell`'s `Apache-2.0 OR GPL-2.0-only`) pass.
  The decision uses the **allowlist** `PERMISSIVE_LICENSES`, so **an unfamiliar SPDX identifier
  goes red regardless of whether it is copyleft** — decide on its substance before adding it to the table. If it were a denylist
  (a form that lists copyleft spellings), a spelling not in the table would pass silently.
- **Check that the `license` field and the bundled files do not disagree.** `unrar_sys` declares `MIT OR Apache-2.0`,
  but the UnRAR source in `vendor/` carries its own terms.
  **The check above does not catch this disagreement** (it looks only at the declaration). Look at the bundled files by eye.
- **A `-sys` crate that vendors C/C++ code** is not covered by RustSec. Read the upstream version
  of the vendored tree and add it to the table in [Supply-Chain Audit §2](supply_chain.md#vendored-cc-code).
- When more items need a notice, add them to [THIRD-PARTY-NOTICES.md](../../../THIRD-PARTY-NOTICES.md).
  The same test also reconciles the declared number of crates, so if you do not recount, it goes red.
- **Do not add the copyright notice of each crate by hand.** At every release,
  `src/bin/gen_third_party_licenses.rs` generates `THIRD-PARTY-LICENSES.md` and bundles it into the zip
  (#1513). For crates that do not bundle a license file, the SPDX text is filled in,
  and the fact that it was filled in is shown at the top of the list. If an identifier is looked up for which there is no text in `packaging/spdx/`,
  **the generation fails and the release stops**, so add the text before running it.

---

## Machine scan (gitleaks)

Back up the results of the manual scan (`git log -S` / `git grep`) mechanically.

```bash
gitleaks git --log-opts="--all" --redact --report-path ../gitleaks-report.json .
```

The `detect` subcommand was split into `git` / `dir` in 8.19, so the old way of writing it (`gitleaks detect
--source .`) does not work. Put the report outside the repository (even with `--redact`, the
location of the detected value remains).

If something is detected, judge one by one whether it is a real credential or a sample value. For
what you judge to be a false positive, put its fingerprint in [`.gitleaksignore`](../../../.gitleaksignore) **with the reason written** —
an exclusion is an operation that *throws away*, so leave it in a form that lets you redo the judgment later.

### Result of 2026-08-23 (gitleaks 8.30.1, 1,348 commits, 25.16 MB)

5 detections, **all false positives**.

| Count | Rule | What it actually was |
| ---: | --- | --- |
| 3 | `private-key` | Throwaway ed25519 keys of the test SFTP server (`src/infrastructure/sftp_filesystem/server_test.rs`): the host key of the server started in-process, the client key for agent registration, and a separate key for verifying the rejection route |
| 2 | `generic-api-key` | The i18n message key `name_key: "cmd-m365-logout"`. The rule reacted to "a name that contains `key` + a hyphen-separated value" |

There is not a single real credential. `AKIAEXAMPLE` / `AKIAIOSFODNN7EXAMPLE` are rejected by gitleaks' own AWS rule
as sample values, and did not come up as detections.

The details are also left in the comments on #1511.
