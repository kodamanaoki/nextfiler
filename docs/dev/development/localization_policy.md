# Localization Policy

This document decides which UI languages NextFiler adds beyond Japanese and English, and how their
translations are made and kept up to date (#2599, parent #2583). It is the starting point of the
two steps that follow it: the infrastructure for more than two languages (#2600) and the layout
work for long text (#2601). How the documents themselves moved to English is a separate policy,
the [English Migration Policy](english_policy.md); this document is about the catalogs only.

---

## 1. Where things stand

The state at #2599, which every decision below starts from:

| Item | State |
| --- | --- |
| Catalogs | `assets/i18n/en/nextfiler.ftl` and `assets/i18n/ja/nextfiler.ftl`, 2,559 messages each; the English values hold about 13,000 words (about 24,000 for the whole file, comments and message IDs included) |
| Reference locale | `en` — the unit tests in `src/infrastructure/i18n.rs` compare every other locale against it (`REFERENCE_LOCALE`) |
| Key parity | `all_locales_have_identical_message_keys` and `shared_messages_have_identical_variables` fail when a locale misses a key or uses other variables. They already compare **every embedded locale** (`comparison_locales`), so a new catalog directory is checked the moment it exists |
| Access keys | Menus put the key at the end as `(&X)` in every locale, and `menu_access_keys_agree_across_locales` binds the letter across locales — for `menu-*` only. Other English labels use the inline form (`&Overwrite`), which `ja` turns into a trailing `(&O)` with the same letter |
| Run-time fallback | `fallback_language = "en"` in `i18n.toml`: a message missing from the selected locale is resolved in English |
| Language resolution | `build_loader` takes the configured `language`, or the Windows display languages when it is unset; `language_code` reports **only the language subtag** (`zh-CN` → `zh`) |
| Language panel | Two fixed entries: index 0 is `ja`, everything else is `en` (`panel_language.rs`) |
| Plurals | English avoids them (`file(s)`); a handful of messages select on `0` / `other` |
| Dates | Every date the app shows uses a fixed numeric form (`%Y/%m/%d %H:%M`, with `:%S` in some places): the file list, the overwrite and verification dialogs, the preview, the job and notification history and the operation log — not the user's regional format |
| Fonts | The UI font (Segoe UI Variable) has no CJK glyphs; Japanese is drawn through GDI font linking, which the layout measurements already account for |

What #2600 changed in the rows on access keys, language resolution and the Language panel is described in §4.1.

---

## 2. Which languages

### 2.1 Criteria

1. **Who would use it.** NextFiler is a Windows-only desktop file manager. A language is worth
   adding when a large group of Windows desktop users prefers it to English.
2. **Whether we can keep it correct.** There is no native speaker on the project for any language
   beyond Japanese and English. Every added language is text that cannot be proofread before it
   ships (§3), so the number of languages is kept small until users start correcting them.
3. **What it tests.** Each language of the first wave is also chosen for a technical property that
   would otherwise go unchecked, so that #2600 and #2601 meet their hard cases with the first
   languages rather than later ones.

### 2.2 First wave

| Language | Tag | Why |
| --- | --- | --- |
| Simplified Chinese | `zh-CN` | The largest group of Windows users after English. It is also the first tag with a region: it proves that #2600 keeps the region (`language_code` dropped it before #2600) and leaves room for `zh-TW` |
| Korean | `ko` | A large desktop user base, and the first script (Hangul) that reaches the screen only through font linking and was never measured in the layout |
| German | `de` | A large desktop user base in Europe, and the language whose text runs longest: it is the case that #2601 measures buttons, column headers and dialogs against |

Each of them gets its own Issue under #2583 for the translation itself.

### 2.3 Second wave

French (`fr`), Spanish (`es`), Brazilian Portuguese (`pt-BR`), Traditional Chinese (`zh-TW`) and
Russian (`ru`). They are filed once the first wave has shipped and at least one of its languages
has received a correction from a user — that is the evidence that §3.3 works for languages nobody
on the project reads. Russian is the first language whose plurals need more than `one` / `other`
(§4.3).

The second wave was filed ahead of that condition: Spanish (#3018), Brazilian Portuguese (#3019)
and French (#3020) were filed before any first-wave language had a correction from a user. The
first wave showed that a whole catalog is translated and checked in a short time (#2958, #2959,
#2960), so waiting for a correction cost more readers than it saved work. Whether §3.3 works is
still to be seen after these languages ship, as it is for the first wave. Traditional Chinese and
Russian keep the condition.

### 2.4 Not now

- **Right-to-left languages** (Arabic, Hebrew, Persian). Mirroring a Win32 window
  (`WS_EX_LAYOUTRTL`) changes the coordinates of every owner-drawn view, the tab bar, the tree and
  the drag-and-drop hit tests. That is a project of its own, not a translation, and #2601 does not
  take it on. Revisit it only when someone asks for a specific RTL language.
- **Languages added on request without a reviewer.** A pull request that adds a whole new
  language is welcome only from someone who reads it; otherwise the language waits for its wave.

---

## 3. How translations are made

### 3.1 Source text

The English catalog is the source of every translation, including Japanese from now on. A message
is translated from its English value, never from another translation, so that an error in one
locale does not spread to the others. When the English text is unclear enough that a translator
has to guess, fix the English first.

### 3.2 First translation

A new language is translated as a whole, in one PR per language:

- The translation is made with an LLM from the English catalog, message by message, keeping every
  message ID, variable, selector and access key (`(&X)`, [guide.md](guide.md) §1.7) intact.
- The terms of the [glossary](../glossary.md) are fixed first. The PR adds a term list for the
  language — the translation of every UI term in the glossary — as a comment block at the top of
  the new catalog, and the catalog follows it. A term is chosen as Windows Explorer in that
  language names the same thing, unless the glossary's *Notes* say NextFiler means something else.
- Access-key letters stay as they are in English in every language, as Japanese already does;
  translating them would break the rule that the same operation has the same keystroke after
  switching languages, and could make two buttons of one dialog share a key. Every translated label
  carries its key **at the end**, `(&X)` with the English letter — also where English writes it
  inline: `&Overwrite` becomes `Überschreiben(&O)`, never `&Überschreiben`. Menus are bound by
  `menu_access_keys_agree_across_locales`, and the labels outside menus by
  `labels_keep_their_access_key_across_locales` in `src/infrastructure/i18n.rs`: the same letter as
  English, a trailing `(&X)` in translations (a following `:` or `...` is allowed) and no bare `&`
  (a literal one is written `&&`).
- The comment lines of the English catalog are not copied; the catalog of a translation carries
  only its own term list and comments about the translation itself.
- **Japanese is the exception** that keeps the form it already has: its comments are translations
  of the English ones, and its terms are held by the glossary's Japanese column and `JA_TERMS`
  ([guide.md](guide.md) §1.2) instead of a term list in the catalog. Wherever this document says
  "the term list of a catalog", for Japanese read those two.

### 3.3 Corrections

Users who read the language are the reviewers, with the language in the title of the report. A
wrong term or a sentence that reads badly is reported with the feature request form (it asks for an
improvement); a truncated or overlapping label is a display defect and goes through the bug report
form. A correction changes the value in the catalog and, when it changes a term, the term list at
the top of that catalog in the same PR.

### 3.4 Adding or changing a message

The rule of [guide.md](guide.md) §1.7 — "add a key to every catalog, with the same variables" —
stays for every language, not only `en` and `ja`:

- **A new message is added to every catalog in the same PR**, translated with the term list of each
  catalog. The key-parity tests keep failing otherwise, which is the point: a catalog that is
  allowed to fall behind is never caught up.
- **A changed English message is retranslated in every catalog in the same PR** when its meaning
  changed. A change that only fixes English spelling or punctuation does not need it.
- The run-time fallback to English (§1) is a safety net for a defect, not a way to ship a message
  untranslated.

This puts the cost of a new message on the PR that adds it. With three more languages that is
three more lines per message, made by the same LLM pass that the author already uses for Japanese;
the cost is what keeps the number of languages small (§2.1).

---

## 4. What #2600 and #2601 take from this

### 4.1 #2600 — infrastructure

What was decided and done:

- **The region is kept.** `language_code` used to return only the language subtag, so `zh-CN` and a
  later `zh-TW` would have looked the same to the language panel, to `<html lang>` on the OAuth
  callback page and to the configuration. It now reports the whole tag, and the configured value
  carries the full tag too.
- **One catalog is shown, and the rest is English.** `build_loader_from` loads the catalog of the
  first requested language that has one (`best_catalog`), plus English. A message missing from that
  catalog is resolved in English, never in the catalog of the next Windows display language, so one
  screen does not mix three languages.
- **Windows display languages are matched with the script.** `zh-Hans-CN`, `zh-Hans`, `zh` and
  `zh-SG` reach the `zh-CN` catalog. `zh-TW`, `zh-HK` and `zh-Hant*` do **not**: Traditional
  characters shown through a Simplified catalog would be wrong text, not a fallback, so they stay on
  English until a `zh-TW` catalog exists (a decision made for #2600).
- **Portuguese of Portugal reads the Brazilian catalog** (#3019). `pt`, `pt-PT`, `pt-AO` and
  `pt-MZ` reach the `pt-BR` catalog (the third step of `best_catalog`, the first candidate of the
  same language). Unlike `zh-TW`, nothing here is wrong text: the spelling is shared since the 1990
  agreement and only the vocabulary differs, so the Brazilian catalog reads better than English. A
  `pt-PT` catalog would win the moment it exists. Pinned by
  `portuguese_of_portugal_reads_the_brazilian_catalog`.
- **French spacing before punctuation** (#3020). The `fr` catalog writes a no-break space U+00A0
  before `:` `;` `?` `!` and inside `« »`. Not U+202F: Meiryo UI, Yu Gothic UI and MS UI Gothic
  have no glyph for it (measured with `GetGlyphIndicesW`). Not a plain space: it lets the mark
  wrap alone onto the next line. A separator the code composes (`format!("{}: {}")`) keeps the
  English form. Pinned by `french_punctuation_uses_a_no_break_space`.
- **The language list comes from the catalogs.** The Language panel lists
  `i18n::available_languages()`: each embedded catalog, shown by its own `language-self-name` (the
  name a speaker of that language recognizes, not its English name). The selected row is the
  catalog that is being shown. An unchanged selection writes nothing, so a `language` such as
  `ja-JP` or `it`, or an unset one, survives pressing OK; a changed selection writes the tag of the
  catalog.
- **Adding a language touches nothing else for the list.** Create
  `assets/i18n/<tag>/nextfiler.ftl`, with the canonical tag (`zh-CN`, not `zh_cn`) as the directory
  name, and put `language-self-name` in it on one line. The panel, the matching and the
  key-parity tests pick the catalog up from the directory.
- **The missing-key check needs no new test**: it already covers every embedded locale (§1).
  What #2600 added is the access-key check of the labels outside menus (§3.2). The new languages
  join `JA_TERMS`-style spelling checks only when a language turns out to need one.
- **Parity does not see an English copy.** A value copied from English passes the key-parity
  tests, so a shared helper fails on a value that is wholly the English one, beyond a listed set
  of names. It is used by `zh_cn_catalog_copies_no_english_value_and_has_no_kana` (#2958) and
  `de_catalog_copies_no_english_value_and_has_no_kana` (#2960) and
  `es_catalog_copies_no_english_value_and_has_no_kana` (#3018) and
  `pt_br_catalog_copies_no_english_value_and_has_no_kana` (#3019) and
  `fr_catalog_copies_no_english_value_and_has_no_kana` (#3020), which also fail on kana, and by
  `ko_catalog_copies_no_english_value_and_has_no_han_or_kana` (#2959), which also fails on Han
  and kana except for the one message that shows a Japanese sample on purpose. A value translated
  only in part is not detected. A later language adds its own check when it needs one.
- **Text outside the catalogs** (§3.3 of the English Migration Policy) is collected into them, so
  that a new language does not leave English or Japanese behind on some screen. #2600 moved the
  default name of *New File* (`new-file-default-name`; it was the literal `New File`). What stays
  outside on purpose:
  - units (`KB`);
  - key names (`Ctrl`, `Delete`): they keep this spelling in every catalog, German included. The
    key bindings and the keyboard shortcut list spell them in code, so `Strg` in a catalog alone
    would show two spellings on one screen (#2960);
  - format names (`Plain Text (.txt)`), and proper nouns by the convention on `label` in
    `src/domain/google_export.rs`;
  - `Debug` / `Release`, which are cargo profile names;
  - service names (`OneDrive Personal`, spelled the same in the `ja` catalog);
  - dates, which keep their fixed numeric form (§4.3).

  English text inside the payload of an `AppError` also remains; it is tracked by #2972.

### 4.2 #2601 — layout

German is the measuring stick for length (expect labels 30–40% longer than English), and Korean
and Simplified Chinese for glyph height and font linking. Fixed widths that were measured on
English and Japanese text (for example the label columns of `batch_rename_dialog.rs` and
`sharepoint_site_dialog.rs`) are the first places to check. Font linking depends on the system
locale of Windows — on a Japanese system, Han characters shared with Japanese may be drawn with
the Japanese face — so Korean and Chinese are measured with Windows set to that language as well.
RTL is out of scope (§2.4).

What #2601 found and decided:

- **Text was cut off in every language, not only German.** The running settings dialog cut off 54
  controls across the five catalogs, Japanese included. The main window's menu bar, tabs and column
  headers fit. The fix makes the settings dialog 820 × 540 with a tree of 220 (96 DPI), and each
  panel reserves what its longest catalog needs. A language with shorter text sees blank space
  instead of a cut-off line. (#3004 later widened it to 848 for an outer margin; the panel content
  keeps the same 568 width, so what #2601 measured still holds.)
- **A fixed message is measured, not estimated.** `assert_label_fits_in_every_catalog` and its
  siblings in `src/presentation/dialogs/layout_constants.rs` measure the message with `DrawTextW`
  in every catalog, at four DPIs, with the fonts the dialog can use. They replace the row estimate
  that read only `ja` and `en`. Because the catalogs are listed from the directory, a new language
  is checked without a test change.
- **The running app is scanned as well.** A test sees the messages it names; a label filled in at
  run time or a control nobody listed escapes it. `tools/scan_text_fit.py` measures every visible
  control, so run it when a catalog is added:

  ```powershell
  python tools/scan_text_fit.py --dialogs en ja de ko zh-CN es pt-BR fr
  ```

  It reports nothing outside the accepted classes in its docstring. It does not reach the
  authentication dialog, the SharePoint site dialog or the finish-action countdown, which need a
  real account or a power action; the fit tests of those dialogs cover their wording.
- **Not measured:** Windows set to Korean or Chinese, which needs the development machine's display
  language changed. The measurements above were made on a Japanese Windows, where Han characters
  shared with Japanese may be drawn with the Japanese face.

### 4.3 Plurals and formats

- Fluent chooses the plural category by the locale's CLDR rules, so a translation may select on a
  count (`[one]`, `[few]`, `[many]`, `*[other]`) even where the English message does not — on a
  variable that the English message already uses, since `shared_messages_have_identical_variables`
  fails on any other. Keeping a selector intact (§3.2) means not dropping one; adding one for the
  language's grammar is allowed. The English `file(s)` style is not copied into languages whose
  grammar has a better form.
- An English message that can be shown with a count of one either selects on the count (a
  multi-line `{ $count ->` with `[one] { $count } item` and `*[other] { $count } items` on lines
  of their own) or uses wording that reads
  right for any count (`file(s)`, `{ $count } selected`); a bare plural noun after a count reads
  `1 items` (#3056). `tests/i18n_english_plural_test.rs` fails on an English count followed by a
  plural noun, and on a count that another catalog selects on while English neither selects nor
  writes `(s)`; a message reached only with two or more, or with a constant, is listed there with
  its reason.
- A translation that can show a count of one also selects on it, or uses wording without a
  counted noun. Seconds may be written with the unit `s` instead of a counted noun (`in 5 s`), and
  must be where a selector cannot be used: a fit-tested label, or a value passed as text such as
  MEGA's retry-after.
  `tests/i18n_translated_plural_test.rs` fails on a counted value (English selects on it or writes
  `(s)`, or any catalog selects on it) followed by a word in a language that distinguishes plurals;
  the exceptions are listed there with their reasons (#3085).
- A selector on a count needs the count as a number. A count passed as a string
  (`count = n.to_string()`) never matches `[one]` and always takes `*[other]`, because Fluent
  compares a string selector literally. So a message that selects on a count receives a number
  (#2960); `tests/i18n_count_selector_test.rs` fails on a `.to_string()` in the arguments of one.
- The dates stay in their fixed numeric form everywhere for now; making them follow the regional
  format is a separate decision, not part of adding a language, and it changes every place listed
  in §1 at once, so that the list and the dialogs never disagree.
