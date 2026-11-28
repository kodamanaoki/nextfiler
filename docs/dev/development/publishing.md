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
| Bundled files | The copyright notice of each crate, and the CycloneDX SBOM of the same crates, go into the release zip | `tests/third_party_licenses_test.rs` |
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
- At that time the only remaining issues were taken to be the personal email address (author) and local paths.
- Rewriting would change the SHA of every commit and break every commit reference left in existing PRs / Issues.
  **What we would break is large compared with what we would gain.**

**The decision stands after the pre-publication audit** (#3202, read-only part done on 2026-11-24;
the owner decided on 2026-11-24). The audit found more kinds of personal values in the history than
the two above — in past diffs, including lines that a merged change has since removed from the tree,
in pull request refs and in a few commit messages. Removing any of them would mean rewriting the
history, so they are accepted for the same reason (see [What we decided to leave](#what-we-decided-to-leave)).
What could be cleaned without touching the history was cleaned: the text of Issues, PRs, comments and
reviews and its edit history (not accepted, but redacted — see the table).

---

## What we decided to leave

| What is left | Reason |
| --- | --- |
| `kodamanaoki/nextfiler` | The destination of the update check (#803). It is used in `src/infrastructure/github_release_source.rs` / `src/application/update_check_service.rs` / [Settings and configuration](../specs/operations/configuration.md) / [Release procedure](release.md), and also for the repository URL in the About dialog (`REPOSITORY_URL` in `src/presentation/dialogs/about_dialog.rs`) and for `repository` in `Cargo.toml`. **Required by the implementation** |
| `AKIAEXAMPLE` / `AKIAIOSFODNN7EXAMPLE` | Sample access key IDs that AWS uses in its official documentation. They do not exist |
| Stray work files left in the history | `check_err.txt` (empty), `test_config_cmd.toml`, `build.bat`, `.agent/`. None of them contains secrets, and removing them would require rewriting the history |
| Personal email address (author, and committer in a few pull request refs) | 750 of the 2,084 commits on `main` (counted on `main` at `2505bab0`, 2026-11-27; the committer of every commit on `main` is a noreply address). Counted over every ref, including pull request refs, the number is larger, and a few commits that only pull request refs reach also have a personal address as the committer; both are accepted with the rest (owner, 2026-11-24). The cost of rewriting is the same as above. The figure written here before, 749 (as of 2026-08-23), was one short: `main` already had 750 both at the commit that the change writing it was based on and when it was merged, and the record does not show how it was counted |
| Other personal values in the history | In past diffs (including lines that a merged change has since removed from the tree), in pull request refs and in a few commit messages. Accepted by the owner on 2026-11-24, because removing them means rewriting the history. The [check of the tree](#personal-values) keeps the current tree free of them |
| Names of the development and test environments in the history | Generic names and paths of the development environment that carry no account name, internal addresses that appear to be for testing, and identifiers generated by tools or already cut short. They do not identify a person or reach anything from outside, so they were left |
| Issues, PRs, comments and reviews | **Not accepted but cleaned** in the audit of 2026-11-24: personal values were redacted in 163 places and 181 old revisions of the edit history were deleted, and the check that followed found none of the searched values in the current text or in the remaining revisions. Left without redaction on purpose: the public attribution name, the kinds in the row above, and two attached images. Text added since the audit is looked at again right before the switch (#3202) |

---

## Commit author

**The commits on `main` have used a noreply address as the author since 2026-08-23**, and the
committer of every commit on `main` is a noreply address (checked on `main` at `2505bab0`,
2026-11-27). From 2026-04 to 2026-08-23 the author was a personal email address — the 750
commits in [What we decided to leave](#what-we-decided-to-leave).

The squash merge is done on the GitHub side, so what goes into the author is **the email setting of
the GitHub account, not the local `git config user.email`**. The author is a noreply address only
while **Keep my email addresses private** under Settings → Emails on github.com is on; it cannot be
set on the repository side. Keep it on: if it is turned off, new commits get the personal address
again.

To recount without printing any address:

```bash
git log origin/main --format=%ae | grep -vc noreply
```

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
  from `cargo metadata`, narrowed to the crates `cargo tree --edges normal --target all` says a build compiles
  (the resolver of `cargo metadata` also reports crates that only a dev-dependency's features turn on, #3209), and goes red if any crate cannot be satisfied by permissive licenses alone.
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
  `src/bin/gen_third_party_licenses.rs` generates `THIRD-PARTY-LICENSES.md` and the CycloneDX `SBOM.cdx.json` (`--sbom`) and bundles them into the zip
  (#1513). For crates that do not bundle a license file, the SPDX text is filled in,
  and the fact that it was filled in is shown at the top of the list. If an identifier is looked up for which there is no text in `packaging/spdx/`,
  **the generation fails and the release stops**, so add the text before running it.

---

## Machine scan (gitleaks)

Back up the results of the manual scan (`git log -S` / `git grep`) mechanically.

**Scan a fresh mirror of GitHub, not your checkout**, and run it from outside the repository:

```bash
IGNORE="/path/to/your/checkout/.gitleaksignore"   # absolute path of the file in your checkout
git clone --mirror https://github.com/kodamanaoki/nextfiler.git nextfiler-scan.git
cd nextfiler-scan.git
# The pass criterion: every branch and tag on GitHub
gitleaks git --log-opts="--branches --tags --diff-merges=first-parent" --redact \
  --gitleaks-ignore-path "$IGNORE" --report-path ../gitleaks-heads-tags.json .
# Once before the switch, for comparison only: the commits that only pull request refs reach
gitleaks git --log-opts="--glob=refs/pull/* --not --branches --tags --diff-merges=first-parent" --redact \
  --gitleaks-ignore-path "$IGNORE" --report-path ../gitleaks-pull.json .
```

`--diff-merges=first-parent` is needed because gitleaks reads `git log -p`, which shows no diff for a
merge commit: a line that only a merge brought in (a conflict resolution, for example) would not be
scanned. `main` is squash-merged and has no merge commits, but pull request refs do.

**Why this scope** (decided by the owner, 2026-11-25). A local checkout has branches that were never
pushed and lacks those that were, so `--all` there does not scan what becomes public. A mirror holds
exactly the refs of GitHub: its branches and tags are what the repository shows, and **the scan
passes when it reports nothing that `.gitleaksignore` does not explain**. Pull request refs become
visible too, but each of their commits has its own fingerprint, so registering them would double the
file with entries for content that is already judged. Instead, they are scanned once and compared by
content: each detection is either the same matched line as a registered one, or something else — and
**something else stops the switch** until it is judged like any other detection. Commits that no ref
reaches are not published and are out of scope.

**Compare against the commit, not the report.** `--redact` masks the matched text in the report as
well, so two different values look the same there. Use the report only for the location
(`Commit`, `File`, `StartLine`, `EndLine`): in the mirror, read **the whole range from `StartLine`
to `EndLine`** of that file at that commit (`git show <commit>:<path>`) and compare it with the range
of each registered detection read the same way, on your own machine and without printing it
(comparing hashes of the ranges is enough). A rule such as `private-key` matches several lines, and
such detections can share their first line, so comparing only `StartLine` is not enough. The ranges
of the registered detections come from a scan of heads and tags without `.gitleaksignore` (gitleaks
reads a `.gitleaksignore` in the scanned directory on its own, and also one in the current
directory — a run started inside the checkout picks up the checkout's file — so keep none in
either).

The `detect` subcommand was split into `git` / `dir` in 8.19, so the old way of writing it (`gitleaks detect
--source .`) does not work. Put the reports outside the repository (even with `--redact`, the
location of the detected value remains).

If something is detected, judge one by one whether it is a real credential or a sample value —
re-check it yourself rather than copying an earlier verdict. For
what you judge to be a false positive, put its fingerprint in [`.gitleaksignore`](../../../.gitleaksignore) **with the reason written** —
an exclusion is an operation that *throws away*, so leave it in a form that lets you redo the judgment later.
**Do not quote the matched text in the reason, here or in this document**: the explanation is
scanned too, and a quote is detected again in every later commit that holds it (four of the
detections of 2026-11-24 were such quotes). After writing a reason, scan the new commits
(`gitleaks git --log-opts="origin/main..HEAD" --redact --report-path ../gitleaks-branch.json .` in
the checkout) and check that the count did not grow.

### Result of 2026-08-23 (gitleaks 8.30.1, 1,348 commits, 25.16 MB)

5 detections, **all false positives**.

| Count | Rule | What it actually was |
| ---: | --- | --- |
| 3 | `private-key` | Throwaway ed25519 keys of the test SFTP server (`src/infrastructure/sftp_filesystem/server_test.rs`): the host key of the server started in-process, the client key for agent registration, and a separate key for verifying the rejection route |
| 2 | `generic-api-key` | The `name_key` field of a command entry, whose value is the id of an i18n message. The rule reacted to "a name that contains `key` + a hyphen-separated value" |

There is not a single real credential. `AKIAEXAMPLE` / `AKIAIOSFODNN7EXAMPLE` are rejected by gitleaks' own AWS rule
as sample values, and did not come up as detections.

The details are also left in the comments on #1511.

### Preliminary scan of 2026-11-24, registered on 2026-11-27 (#3270)

The read-only audit of #3202 scanned heads and tags with gitleaks 8.30.1 and found 11 detections
besides the 5 above. Each was re-checked on 2026-11-27 against the content of its commit and
**registered in `.gitleaksignore` with its own reason**; none is a credential.

| Count | Rule | What it actually was |
| ---: | --- | --- |
| 4 | `generic-api-key` | The explanation of the entry above, in `.gitleaksignore` and in this section, quoting the matched text (reworded in #3270) |
| 4 | `generic-api-key` | Made-up API-token values of the Seafile and credential unit tests, sent only to a local mock |
| 1 | `generic-api-key` | A MEGA hashcash challenge copied from a comment in the public MEGA SDK (compared with it on 2026-11-27); a proof-of-work challenge, not a credential |
| 1 | `private-key` | The key of the self-signed certificate of the FTPS mock server, used only inside the test process |
| 1 | `dropbox-api-token` | A provider type name in a table of storage names, taken for a token |

After registration, on 2026-11-27 (mirror with `main` at `2505bab0`, 2 branches and 2 tags; the
commit counts below are what gitleaks reports as scanned, which is a little lower than what
`git rev-list --count` gives for the same refs — 2,088 and 5,301):

- **Heads and tags** (2,076 commits scanned): **0 detections** with `.gitleaksignore`.
- **Pull request refs** (5,275 commits scanned that only those refs reach): 16 detections, **all the same
  content as the registered entries** over the whole range of each detection (also with merge
  diffs); none different. They are not registered.

### Final scan of 2026-11-28 (#3202)

gitleaks 8.30.1, on a fresh mirror of GitHub with `main` at `13a4b0a7` (v0.2.0 merged; 1 branch, 2 tags), run as
written above. The commit counts are what gitleaks reports as scanned (`git rev-list --count` gives
2,101 and 5,363 for the same refs).

- **Heads and tags** (2,089 commits scanned, 72.42 MB): **0 detections** with `.gitleaksignore` —
  the pass criterion is met. Without it, 16 detections, whose fingerprints are exactly the 16 entries
  of `.gitleaksignore`: nothing new, and no entry without a detection.
- **Pull request refs** (5,358 commits scanned that only those refs reach): 16 detections, **all the
  same content as a registered detection** over the whole `StartLine`–`EndLine` range (compared by
  hash, with merge diffs); none different. They are not registered.

The commit that adds this record was scanned too (`origin/main..HEAD`); its result is on the pull
request.
