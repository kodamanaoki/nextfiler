# Obtaining a migemo Dictionary

The feature that matches Japanese file names with romaji in [incremental search](../specs/operations/incremental_search.md#migemo-searching-japanese-file-names-with-romaji) (#864) **does not bundle a dictionary file**.
This document explains why it is not bundled, which one to choose, and how to configure it.

---

## Why it is not bundled

The widely used migemo dictionaries are all generated from the [SKK dictionary](https://github.com/skk-dev/dict).
The SKK dictionary is GPL, and a dictionary generated from it inherits the GPL.
NextFiler is [MIT](../../../LICENSE) (#1511), so including GPL data in the distribution would make
the whole distribution GPL.

Instead, the design is that **the user places a dictionary and points to it in the settings**. While no dictionary is set,
incremental search works as before with ASCII matching (the method of `[incremental_search] match_mode`) (the feature does not degrade).

Note that a dictionary under BSD-3-Clause in the table below is compatible with MIT, so **bundling it is
possible license-wise**. However, whether to bundle it comes down to a judgment about distribution size and keeping up with updates, and
we have not yet considered it. At present no dictionary is bundled.

---

## Dictionary choices

What NextFiler reads is a dictionary in **plain text format** (`migemo-dict`). One reading per line, with
a tab-separated `reading (hiragana)` followed by the words.

```text
けっさん	決算
けっさく	傑作	欠作
```

The binary `migemo-compact-dict` cannot be read.

| Source | License | Generated from | Size |
| --- | --- | --- | --- |
| [oguna/yet-another-migemo-dict](https://github.com/oguna/yet-another-migemo-dict) | **BSD-3-Clause** | Mozc's single-kanji dictionary + UniDic | 89,177 readings / 2.6MB |
| [oguna/migemo-dict-latest](https://github.com/oguna/migemo-dict-latest) | **GPL** (derived from the SKK dictionary) | SKK-JISYO | 160,718 readings / 5.0MB |
| The dictionary bundled with [C/Migemo](https://github.com/koron/cmigemo) | **GPL** (derived from the SKK dictionary) | SKK-JISYO | — |

For both of the first two, extracting `migemo-dict.zip` from the release gives `migemo-dict`.

**Guidelines for choosing**:

- If you are using it only in your own environment, the GPL version with the broader vocabulary gives better hits.
- The single-kanji dictionary (the BSD version) registers many readings for one kanji, so **noise can increase**.
  For example, the kanji `決` (*ketsu*, "decide") can also be looked up by the reading `しゃく` (*shaku*) (because Mozc's single-kanji data
  includes it), so typing `sya` can match a file named `決算資料.xlsx` (*kessan shiryō*, "settlement documents"). This is not NextFiler's
  implementation but a property of the dictionary data.
- With either version, the reading `けっさん` (*kessan*) looks up the word `決算` (*kessan*, "settlement").

---

## Character encoding

At load time it tries UTF-8 → CP932 → EUC-JP in that order and takes the first one in which no replacement occurred
(because C/Migemo distributes its dictionary in three kinds of encoding). Both of the above two distributions
are UTF-8, so normally you do not need to be aware of this.

---

## Settings

"Search > Incremental search" in the settings dialog, or `config.toml`:

```toml
[migemo]
enabled = true
dict_path = 'C:\tools\migemo\migemo-dict'
```

**Write the path as a literal string (`'…'`).** With `"…"`, `\t` and the like are interpreted as escapes,
the TOML breaks, and the whole configuration falls back to the defaults.

The settings dialog shows the result of loading the dictionary (the number of readings, or the reason for a failure).
Even with a wrong path, search silently falls back to the previous behavior, so if you think it is not taking effect, look here.

For the detailed setting items, see [Settings specification 1.10](../specs/operations/configuration.md#110-migemo-migemo).

---

## When updating the dictionary

| Situation | How to trigger a reload |
| --- | --- |
| It was placed at a different path | Change the path in the settings dialog and press OK or Apply |
| The previous load had **failed** (you fixed a forgotten placement or a wrong path) | Press OK or Apply in the settings dialog (the path need not be changed) |
| Only the **contents** of the dictionary at the same path were replaced | Restart the app |

Only the third is not reflected by OK because it avoids rereading several MB every time OK is pressed while still pointing at the same path
(the settings dialog is OK'd even for changes unrelated to migemo).
