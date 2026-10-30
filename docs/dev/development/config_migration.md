# Config Migration — Versioning and Migration Guide for the Settings Schema

## Background

The settings file (TOML) used to be deserialized straight into the `AppConfig` struct.
That approach can absorb added fields (`Option<T>` / `#[serde(default)]`), but
a breaking change such as **renaming a key, changing a type, or retiring a field**
makes the old settings file that the user already has unparsable, and the settings are lost.

To prevent this, we introduced a mechanism that gives the settings file a schema version number, and on load
converts the raw TOML value of an old version step by step into the shape of the current schema before
deserializing it into `AppConfig` (the counterpart of Dolphin's `.kcfg` + `.upd`).

Conversely, **a change that only loosens reading needs no migration**. Adding
`#[serde(default)]` to required fields (#1289) changes neither key names nor types, and does not
change how values that are already written are read (a missing key just becomes the default instead of a failure), so the version is left as it is.
Whether to raise the version is decided by "does the interpretation of existing files change?".

## Architecture overview

```text
config(v0) ──[migrate v0→v1]──[migrate v1→v2]──► AppConfig(current)
```

### Layer structure

```text
Domain
  CURRENT_CONFIG_VERSION (const)   src/domain/config.rs
  AppConfig.version: u32           (0 when missing, via #[serde(default)])

Infrastructure
  Migration (struct)               src/infrastructure/config_migration.rs
  MIGRATIONS (&[Migration])
  migrate() / read_version()
  ConfigRepository                 src/infrastructure/config_repository.rs
    └── load: raw TOML → read version first → migrate → AppConfig
    └── save: always writes CURRENT_CONFIG_VERSION
```

### Data flow (loading)

The steps of `ConfigRepository::load`:

1. First read the file as a `toml::Value` (a dynamic tree).
2. Get the top-level `version` with `read_version` (missing or non-integer means `0` = v0).
3. With `migrate(&mut value, from)`, apply the applicable `Migration`s in order
   from `from` up to `CURRENT_CONFIG_VERSION`. Finally update `version` to the current value.
4. Deserialize the converted `toml::Value` into `AppConfig`.

If any stage fails, so as not to prevent startup it continues with default values and leaves a warn log
(the error-handling policy of `ConfigRepository::load`). `load_reporting` returns the failure as a
`ConfigLoadFailure`, and it is reported with a toast at startup. The original file that could not be read is
set aside to `.invalid` by `preserve_if_unreadable` (if it cannot be set aside, `save_blocked` stops subsequent
`save` calls), and before an overwriting save the previous contents are kept for exactly one generation in `.bak` (#1290 / #1446).
For details, see [Settings and configuration](../specs/operations/configuration.md) (the section on notifying whole-file fallback and setting aside the original, #1290).

### How versions are handled

| Case | Behavior |
|--------|------|
| No `version` field | Treated as v0; the v0→current migrations are applied |
| `version` = current | No migration. Only `version` is finalized |
| `version` < current | The applicable migrations are applied in order up to the current one |
| `version` > current (future) | Not converted, left as is. Deserialization is attempted on the premise that new fields are absorbed by `Option`/`default` |

### The current `MIGRATIONS`

| Step | Contents |
|----------|------|
| v0→v1 | A no-op. v1 is structurally compatible with the time before the version was introduced (v0), but it is written out explicitly so that the chain is not broken |
| v1→v2 | Drops the `@` from the canonical URL of an SFTP location with an empty user (#1232). Rewrites the keys of `folder_views`, `registered_folders[].path`, and `history.input_history` / `history.history` from `sftp://@host:port/path` to `sftp://host:port/path` |

v1→v2 is a migration that changes the **spelling of values**, not the schema (key names and types).
`VirtualPath::to_canonical_url()` does not just return a canonical URL; it is also used for **string equality comparison**, as in the
keys of `folder_views`, the bookmark toggle check, and the de-duplication of input history, so if you change the spelling on the producing side, the persisted data must be brought into line as well, or existing settings become orphaned
(for history it is not orphaning but the same place being stacked twice, in the old and new spellings).
Once the version has been raised, the same step cannot be applied again, so **when you change a spelling,
find every piece of persisted data that is compared for equality**.
`pinned_folders` is out of scope because `PinnedFolderManager::load_state` normalizes it on load with
`from_string().to_canonical_url()` (for details, see the doc comment of
`strip_empty_sftp_user_from_keys`).

### Why `toml::Value` is the target of conversion

Each `Migration` rewrites a raw `toml::Value` directly, not a typed struct.
This lets you describe conversions that are hard to express with typed structs, such as renaming a key or
merging retired fields, flexibly. There is no need to keep duplicating the whole struct for each version,
and boilerplate stays down.

---

## Steps to add a new migration

As an example, we show absorbing the breaking change "change the type of `theme.font_size` from an integer (`i32`) to a floating-point number (`f64`)"
with a v2→v3 migration (the current version is v2).

### 1. Change the current schema

Change `AppConfig` (and the related structs) in `src/domain/config.rs` to the new shape.

```rust
pub struct ThemeConfig {
    pub mode: String,
    pub font_family: Option<String>,
    pub font_size: Option<f64>,  // Changed from i32 to f64
}
```

### 2. Increment `CURRENT_CONFIG_VERSION`

`src/domain/config.rs`:

```rust
pub const CURRENT_CONFIG_VERSION: u32 = 3;  // 2 → 3
```

### 3. Add a conversion step to `MIGRATIONS`

In `MIGRATIONS` of `src/infrastructure/config_migration.rs`, add a `Migration` **after the
last existing entry** so that `from`/`to` are contiguous. `apply` rewrites the
raw `toml::Value` from the shape of the old schema (v2) to that of the new schema (v3).

> **Important**: In `MIGRATIONS`, `from`/`to` must be contiguous, increasing by
> 1, from 0 to `CURRENT_CONFIG_VERSION` (because `migrate` advances one step at a time; if you
> skip one in the middle, the migrations after it are skipped). Contiguity is
> guaranteed by `test_migrations_chain_is_contiguous`.

```rust
pub const MIGRATIONS: &[Migration] = &[
    // v0→v1: compatible with the time before the version was introduced, so a no-op (do not break the chain)
    Migration {
        from: 0,
        to: 1,
        apply: |_value| {},
    },
    // v1→v2: drop the `@` from the canonical URL of an SFTP location with an empty user (#1232)
    Migration {
        from: 1,
        to: 2,
        apply: strip_empty_sftp_user_from_keys,
    },
    // v2→v3: theme.font_size from an integer to a floating-point number
    Migration {
        from: 2,
        to: 3,
        apply: |value| {
            if let Some(font_size) = value
                .get_mut("theme")
                .and_then(|t| t.as_table_mut())
                .and_then(|t| t.get_mut("font_size"))
            {
                if let Some(n) = font_size.as_integer() {
                    *font_size = toml::Value::Float(n as f64);
                }
            }
        },
    },
];
```

> **Note**: `MIGRATIONS` presupposes contiguous versions (`from` equals the previous `to`).
> v0→v1 needs no substantive conversion (a no-op), but it is written out explicitly
> as a no-op entry `apply: |_value| {}` so that the chain is not broken.

### 4. Add a regression test with fixed TOML of the old version

For every breaking change, add a test that reads a **fixed string** of that old version and verifies that the settings values
are preserved. Never change the sample string of this test in the future
(its role is to detect the regression of old files becoming unreadable).

See the `#[cfg(test)]` block of `src/infrastructure/config_repository.rs`
(`test_load_v0_config_without_version_field` / `test_load_v1_config_with_empty_user_sftp_keys`
are the templates for the v0 / v1 regression tests).

`AppConfig` has the container attribute `#[serde(default)]` (`src/domain/config.rs`, #1289), so
even fixed TOML without `[window]` makes only `window` default, and loading itself does not fail.
The whole thing falls back to defaults when the TOML is broken as TOML, or when a field has a mismatched type
(`ConfigLoadFailure::Parse` / `Deserialize`). If you write a value of the wrong type into the fixed TOML,
**the test ends up looking at the default values instead of the migration result**, so always assert that the field under verification
is read with the expected value.

```rust
#[test]
fn test_load_v2_config_with_integer_font_size() {
    let (_temp_file, repo) = setup_temp_config();
    // A fixed settings file in the v2 format (font_size is an integer).
    let v2_toml = "\
version = 2

[window]
x = 100
y = 100
width = 1280
height = 800
is_maximized = false
is_dual_pane = true
show_tree_view = true

[theme]
mode = \"dark\"
font_size = 14
";
    fs::write(_temp_file.path(), v2_toml).expect("write failed");

    let config = repo.load();
    let theme = config.theme.expect("theme should be present");
    assert_eq!(theme.font_size, Some(14.0));  // Converted to f64
    assert_eq!(config.version, crate::domain::config::CURRENT_CONFIG_VERSION);
}
```

### 5. Verify

```bash
cargo check
cargo test config        # Run only the config-related tests
cargo clippy --all-targets -- -D warnings
```

---

## Notes on the TOML layout

- Top-level scalar values (`version`, `language`, etc.) must be placed **before** the tables (`[window]` and so on).
  In TOML, key-values after a table heading belong to
  that table, so a scalar written after a table ends up in an unintended place.
- `version` is the first field of `AppConfig` and a scalar, and on `save` it is written
  at the top of the file as `version = N` in the output of `toml::to_string`.

## Testing strategy

- **Unit tests of the migration foundation**: the `#[cfg(test)]` block of `src/infrastructure/config_migration.rs`.
  They verify that `migrate` raises the version, leaves a future version alone, and
  that `read_version` handles the missing/present cases.
- **Regression tests (required)**: in `src/infrastructure/config_repository.rs`, put tests that verify that the
  fixed TOML of each old version can be read by the current code. Add one for every breaking change.

CI runs on `windows-latest`.
