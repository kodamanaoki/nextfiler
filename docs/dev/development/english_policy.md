# English Migration Policy

This document decides how NextFiler moves from Japanese to English as the language of its
documentation, source comments and development records (#2593, parent #2582). It is written in
English because it is the first document of the new regime and the reference that every later step
translates against. Terms are fixed in the [glossary](../glossary.md).

Until each step below is merged, the area it covers stays in Japanese and the rules of
[guide.md](guide.md) §1.2 still apply to it. New text follows this document from the day it
is merged (§3.4).

---

## 1. Scope and order

| Step | Issue | Area | Size at #2593 |
| --- | --- | --- | --- |
| D1 | #2593 | This policy, the [glossary](../glossary.md), the English catalog's term fixes, and the guards in §6 | — |
| D2 | #2594 | User-facing text: `README.md`, `docs/user/**`, `packaging/README.dist.md`, `SECURITY.md`, `CONTRIBUTING.md`, and the headings that `src/third_party_licenses.rs` writes into `THIRD-PARTY-NOTICES.md` | 11 Markdown files (6 in `docs/user`), about 4,000 lines |
| D3 | #2595 | `docs/dev/**` | 64 files (all of `docs/dev` except this policy and the glossary), about 38,000 lines; done in #2854–#2858, which also dropped the Markdown half of the Japanese spelling tables (§2) |
| D4 | #2596 | Comments (including doc comments) and non-catalog string literals (§3.3) in `src/`, `tests/`, `build.rs`, `Cargo.toml`, `packaging/*.ps1`, `.github/workflows/*.yml` | 125,000 Japanese comment lines; split per §5 and done in #2859–#2872, the last of which extended the guard of §6.3 to log, panic and assertion messages |
| D5 | #2597 | Commit messages, PR bodies, Issues, `.github/ISSUE_TEMPLATE/*`, and the operating rules in `guide.md` | — |
| D6 | #2598 | The agent configuration under `.claude/` (not tracked by this repository) | — |

**Order.** D2–D4 depend only on D1 and may run in parallel; within them, prefer D2 → D3 → D4.
User-facing text goes first because it is what an outside reader meets first, and `docs/dev/**`
before comments because the documents name the concepts that the comments then refer to.
D5 may also run in parallel, but its switch-over (§3.4) applies to records written after it is
merged, regardless of how far D2–D4 have come. D6 follows D5 (it puts D5's rules into the
commands that write commits, PRs and Issues).

Adding languages beyond Japanese and English is not part of this work (#2583: #2599–#2601). Those
steps start from the English text that D2–D4 produce; the languages and the translation process
are decided in the [Localization Policy](localization_policy.md).

---

## 2. What stays Japanese

- **The Japanese catalog** `assets/i18n/ja/nextfiler.ftl` — the values and their comments. It is a
  translation like any other locale; the English catalog is the reference text (#2599).
- **Test data that is Japanese on purpose**: file names, archive entries, search queries and
  other inputs that exercise non-ASCII handling, migemo, IME-related paths or the Japanese
  catalog. Only the *messages* around them (assertion text, comments) are translated.
- **The Japanese spelling table** `JA_TERMS` in `src/infrastructure/i18n.rs` and its check of the
  ja catalog. Once D2/D3 left no Japanese Markdown, the Markdown half of the check had nothing left
  to read but the glossary's Japanese column, which `tests/glossary_test.rs` already binds to the ja
  catalog; D3 (#2858) therefore dropped that half, and with it `JA_DOC_TERMS`, the table of terms
  that only documents and code used.
- **The Japanese column of the glossary.**
- **History**: existing commits, Issues, PRs and review comments (§3.2).

---

## 3. Decisions

### 3.1 One language for documents: English only

Documents are maintained in English only. No Japanese copy (`README.ja.md`, `docs/user/ja/`) is
kept.

- The application's UI scales to more languages through catalogs; documents do not. Every
  translated copy of `docs/**` is another 40,000 lines that drift independently, and the tests
  that bind documents to the implementation (§4.3) would have to exist once per language.
- A copy that is allowed to lag cannot be trusted, and a copy that may not lag doubles every
  change. Neither fits a repository whose documents are checked against the code.

### 3.2 History is not rewritten

- Existing commit messages are left as they are (rewriting them would rewrite every hash).
- Existing Issues, PRs and review comments are left as they are, open ones included. An open
  Issue may be retitled or summarised in English when someone works on it, but there is no bulk
  translation.
- References such as `(#1234)` in English comments and documents keep pointing at Japanese
  Issues. That is accepted: the reference records *where* a decision was made; the text around it
  must say *what* was decided, in English, without requiring the reader to open the Issue.

### 3.3 Strings that do not go through the catalog

Every Japanese string literal that is not a catalog value is translated together with the
comments of the same file, in D4:

| Kind | Examples | Size at #2593 |
| --- | --- | --- |
| Log messages | `log::warn!("…")` | 265 of 755 calls |
| Panic and assertion messages | `expect("…")`, `panic!`, `assert!(…, "…")` | several thousand lines, mostly in test modules |
| Build and release scripts | comments in `packaging/*.ps1` | — |

They go with the comments because they sit in the same lines and the same review, and splitting
them would mean touching every file twice.

User-visible text that does not go through the catalog (for example the OAuth callback page,
#1658) is a defect of the catalog boundary, not a translation task; collecting it into the catalog
is #2600.

The headings of the generated `THIRD-PARTY-NOTICES.md` are written by
`src/third_party_licenses.rs`; they belong to D2 because the file ships to users.

### 3.4 New text during the transition

From the day this document is merged:

- **New Markdown files are written in English.** This includes the specification documents split
  out in #2592 (#2825–#2839). `tests/english_docs_test.rs` enforces it (§6.2).
- Edits to a document that is still Japanese stay in Japanese, so that a file is never half and
  half; it is translated as a whole in D2/D3.
- New comments followed the language of the file they were in until that file's D4 unit was done,
  and a new source file was written in English, so that D4 did not grow while it ran. Since D4
  finished (#2872) every comment and every log, panic and assertion message is written in English.
  `tests/english_comments_test.rs` enforces it (§6.3).
- Commit messages, PRs and Issues are written in English from the day D5 (#2597) is merged; until
  then they stayed in Japanese. Their format — the commit subject, the PR body and the Issue
  layout — is fixed in [guide.md](guide.md) §2. GitHub Issue templates and labels are English
  from the same day.

---

## 4. How to translate

### 4.1 Faithful, not condensed

Translate the meaning sentence by sentence. Do not summarise, shorten or "clean up" while
translating:

- The long comments and document passages in this repository record *why* something is the way it
  is — the failure that made it so, with its Issue number. Dropping a clause drops the reason, and
  the next reader re-introduces the bug.
- A translation PR whose diff also removes content cannot be reviewed as a translation.

If a passage is wrong or obsolete, fix it in a separate commit (or Issue) that says so.

### 4.2 What to keep verbatim

- Code identifiers, paths, commands, config keys and values, log excerpts, error codes.
- Issue and PR references (`#1234`, `PR#1234`) and their placement.
- Emphasis (`**…**`) — it marks the sentence a reader must not skip.
- Markdown anchors that other files link to. A heading that is translated changes its anchor;
  update every link to it in the same PR (`rg "file.md#"` over the repository).

### 4.3 Tests that read document text

Some tests parse documents and fail when a heading or a sentence changes. They are updated in the
same PR as the translation of the document they read:

| Test | Reads |
| --- | --- |
| `tests/user_docs_test.rs` | `docs/user/**`, `README.md`, every Markdown file (links and anchors) |
| `tests/settings_category_doc_test.rs` | the settings category tree and panel table |
| `tests/publishing_test.rs` | `README.md`, `CONTRIBUTING.md`, `SECURITY.md`, `THIRD-PARTY-NOTICES.md` |
| `tests/architecture_dependency_doc_test.rs` | `docs/dev/architecture.md` |
| `tests/timestamp_support_doc_test.rs` | the timestamp support table |
| `tests/release_package_test.rs` | the code spans in `packaging/README.dist.md`; since #3264, the commands in the code blocks of `docs/dev/development/release.md` (and, in all of its text, no `gh release create`, `upload` or `edit`), and `release.md` and `docs/dev/development/supply_chain.md` must not repeat the cargo-deny version; since #3312 and #3319, the zip contents tables of `docs/user/installation.md` and `release.md`, found by their section headings |
| unit tests in `src/presentation/command_registry.rs` | `docs/dev/specs/operations/commands.md` (`include_str!`) |
| unit tests in `src/presentation/keyboard/binding.rs` | `docs/dev/specs/operations/keyboard.md` (`include_str!`) |

This list is the state at #2593, except for what the row of `tests/release_package_test.rs`
says was added later (#3321). Before translating a document, search `tests/` and `src/` for
its file name; a test that reads it is part of the translation.

### 4.4 Style

- **US English**: *color*, *canceled*, *behavior*.
- **UI labels are quoted exactly as the English catalog shows them**, without the access-key
  suffix: write *View > Layout > Folder Bar*, not *View > Layout > Folder Bar(&6)*. When a label in the catalog and
  a document disagree, the catalog wins; fix the document, or fix the catalog and the glossary
  together.
- **Glossary terms only.** Use the English term from the glossary for every concept it lists, and
  none of the words in its *Do not use* column. A concept that is missing from the glossary is
  added to it in the same PR.
- **Product name**: `NextFiler` / `nextfiler` / `NEXTFILER` as in guide.md §1.2
  (`tests/product_name_test.rs`).
- Sentences in the present tense, active voice where natural. Keep the paragraph structure of the
  source, so that a reviewer can compare the two side by side.

### 4.5 Who translates

Translation units follow the delegation rules in the project's workflow: the main session writes
the plan (the unit, the glossary, the tests that read the files), a coder translates, and the
main session accepts the diff. Review checks three things: nothing was dropped (§4.1), the
glossary was followed (§4.4), and the tests in §4.3 still bind what they bound before.

---

## 5. Splitting D4

D4 is split into units of about 10,000 Japanese comment lines, each its own Issue under #2596 and
its own PR. A unit is a module subtree, so that a reviewer reads related code together. The units
were fixed when D4 started (#2596), from a fresh count of the comment lines that contain Japanese
(for non-Rust files, every line that does):

| Unit | Issue | Scope | Files | Japanese lines |
| --- | --- | --- | --- | --- |
| D4-1 | #2859 | `src/domain` | 68 | 10,878 |
| D4-2 | #2860 | `src/application/job_manager` + `job_manager_test` | 59 | 6,666 |
| D4-3 | #2861 | `src/application` (the rest) | 75 | 9,813 |
| D4-4 | #2862 | `src/infrastructure`: the local, shell and search file systems and the archives | 53 | 10,281 |
| D4-5 | #2863 | `src/infrastructure`: the cloud file systems and their auth | 111 | 9,203 |
| D4-6 | #2864 | `src/infrastructure` (the rest: WebDAV, SFTP, FTP, WPD, config, i18n, …) | 125 | 9,676 |
| D4-7 | #2865 | `window_state`: the file-operation and undo controllers | 21 | 9,098 |
| D4-8 | #2866 | `window_state`: the navigation and view controllers | 19 | 8,045 |
| D4-9 | #2867 | `src/presentation/windows` (the rest) | 85 | 10,152 |
| D4-10 | #2868 | `src/presentation/itemviews` | 48 | 9,537 |
| D4-11 | #2869 | `src/presentation/components` | 82 | 8,839 |
| D4-12 | #2870 | `src/presentation/dialogs` | 104 | 8,220 |
| D4-13 | #2871 | `src/presentation` (the rest: `keyboard`, `command_handler`, `command_registry`, …) | 60 | 9,749 |
| D4-14 | #2872 | `tests/`, `src/tests/`, `src/bin/`, `src/utils/`, `src/*.rs`, `build.rs`, `Cargo.toml`, scripts, workflows, and the other text files (icons, `config.toml.example`, manifests) | 137 | 7,123 |

The exact file list of each unit is its section of `tests/fixtures/english_comments_pending.txt`
(§6.3), not this table. Units do not overlap, and two units never run against the same files at
once. D4-1 to D4-13 may run in any order; D4-14 runs last.

D4-14 ended D4 by extending the guard of §6.3 to log, panic and assertion messages: they must not
contain Japanese (test data is exempt, §2). The pending list has been empty since then.

---

## 6. Guards

§6.1 and §6.2 were added in D1, §6.3 at the start of D4.

### 6.1 Glossary against the catalogs

`tests/glossary_test.rs` reads the UI table of the [glossary](../glossary.md) and fails when

- a row names a catalog key that does not exist in both catalogs,
- the English value of that key does not contain the row's English term, or the Japanese value
  does not contain the Japanese term,
- any English catalog value — including the variants of a select expression, attributes and
  terms — contains a word from a row's *Do not use* column, or
- fewer rows (40) or *Do not use* words (10) are read than the table holds, which means the table
  format changed under the reader.

This is what keeps the glossary true after it is written: renaming a UI term means changing the
catalog and the glossary in the same PR.

### 6.2 New Markdown is English

`tests/english_docs_test.rs` checks every tracked Markdown file. A file must not contain Japanese
unless it is listed in `PENDING_JA` — the documents that D2/D3 have not translated yet. A listed
file that no longer contains Japanese also fails, so the list can only shrink, and D2/D3 remove
entries as they go; it has been empty since D3 finished (#2858). The glossary is exempt because its
Japanese column is the point of it, and so are the documents listed in `JAPANESE_BY_DESIGN` with
the reason their Japanese is data (§2). A document that is English except for a few Japanese
literals (such as the shell text quoted in `commands.md`) is listed in `JAPANESE_LITERALS`
instead, which allows only those literals and keeps the rest of the file under the check.

The same test also checks the GitHub Issue templates under `.github/ISSUE_TEMPLATE/`, which are
not Markdown: from D5 (#2597) on they must not contain Japanese, with no pending list.

### 6.3 New comments and scripts are English (added in D4)

`tests/english_comments_test.rs` is the same guard for everything else that is tracked, added at the
start of D4 (#2596) rather than its end, so that §3.4's "a new source file is written in English"
held while D4 ran:

- **Rust sources**: the comments, doc comments included, must not contain Japanese. Japanese
  quoted in a code span or a code fence inside a comment is treated as test data. The guard cannot
  tell a quoted Japanese sentence from data, so prose put in backticks passes it; review catches
  that.
- **Log, panic and assertion messages** (added in D4-14, #2872): the message argument of the log
  macros, `panic!`, `unreachable!`, `todo!`, `unimplemented!`, `expect` / `expect_err` and
  `assert!` / `assert_eq!` / `assert_ne!` (and their `debug_` forms) must not contain Japanese
  outside a code span. Test data is told apart by position and by backticks: only the message
  argument is read, so the expected value of `assert_eq!(name, expected)` is not checked even when
  it is a Japanese file name, and Japanese test data quoted inside a message goes in backticks, as
  in a comment. A message built with `format!` in place (`.expect(&format!("…"))`) is read like a
  literal one. Other string literals — a `format!` text kept in a variable, the `eprintln!` of a
  tool — are not checked; review catches those.
- **Every other tracked text file** — scripts, workflows, `Cargo.toml`, icons, manifests — must
  not contain Japanese anywhere. Markdown is left to §6.2; the catalogs (`assets/i18n/`) and
  `tests/fixtures/` are exempt (§2).

A file may contain Japanese only while it is listed in `tests/fixtures/english_comments_pending.txt`,
under the heading of its unit. A listed file that no longer contains Japanese fails, so each unit
removes its section in its own PR. The only file that may be added is one split out of a listed
file (a module split moves its comments); it goes under the same unit. The list has been empty
since D4-14 (#2872).
