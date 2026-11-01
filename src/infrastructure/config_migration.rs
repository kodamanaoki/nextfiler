//! Migration of the settings file between versions.
//!
//! If the settings schema is changed destructively (renaming keys, changing types, retiring
//! fields, and so on), old settings files that users already have can no longer be read as they
//! are. To prevent this, the settings file carries a version number, and on load the raw TOML
//! value of an old version is converted step by step into the shape of the current schema
//! before being deserialized into [`AppConfig`](crate::domain::config::AppConfig).
//!
//! ```text
//! config(v0) ──[migrate v0→v1]──[migrate v1→v2]──► AppConfig(current)
//! ```
//!
//! Each [`Migration`] rewrites the raw [`toml::Value`] directly. This makes it easy to describe
//! conversions that are hard to express with typed structs, such as key renames and merging of
//! retired fields (equivalent to Dolphin's `.upd` scripts).

use crate::domain::config::CURRENT_CONFIG_VERSION;

/// One version's worth of conversion step for the settings schema.
pub struct Migration {
    /// The source version.
    pub from: u32,
    /// The target version.
    pub to: u32,
    /// Converts a raw TOML value from the `from` schema to the `to` schema.
    pub apply: fn(&mut toml::Value),
}

/// The chain of migrations, in ascending version order.
///
/// `from`/`to` must be contiguous, advancing by 1 from 0 up to `CURRENT_CONFIG_VERSION`
/// (guaranteed by `test_migrations_chain_is_contiguous`). `migrate` walks this chain in order and
/// advances the current version one step at a time, so omitting a step in the middle would cause
/// the later migrations to be skipped.
///
/// When introducing a new destructive schema change, increment `CURRENT_CONFIG_VERSION` and add a
/// contiguous `Migration` here.
///
/// v1 is structurally compatible with the schema before versions were introduced (v0), so v0→v1
/// needs no real conversion; it is nevertheless spelled out as a no-op entry so that the chain is
/// not broken (if omitted, an existing versionless v0 config would skip v1→v2 and later).
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        from: 0,
        to: 1,
        apply: |_value| {},
    },
    Migration {
        from: 1,
        to: 2,
        apply: strip_empty_sftp_user_from_keys,
    },
];

/// v1→v2: drops the `@` from the canonical URL of an SFTP location with an empty user (#1232).
///
/// `VirtualPath::Sftp`'s `to_canonical_url()` used to emit `sftp://@host:port/path`, with the
/// `@`, even when the user was empty; it now emits `sftp://host:port/path`, aligned with FTP /
/// WebDAV and with the same variant's `address_bar_path`. Persistent data that **compares the
/// canonical URL by equality as a string key** would, in the old spelling, no longer match the
/// new spelling generated at run time and would be orphaned, so it is rewritten here.
///
/// There are three targets.
///
/// - The keys of `folder_views` (`AppConfig::folder_view` prefers an exact match and otherwise
///   matches with case folded; #2302. The rewrite here is needed because sftp is not folded, so
///   in the old spelling a key would not match the new spelling generated at run time and would
///   be orphaned)
/// - `registered_folders[].path` (toggling / removing a registered folder compares `path` by
///   equality)
/// - `history.input_history` / `history.history` (both are lists of `to_canonical_url()` strings
///   as they are). In particular `HistoryManager::add_history` deduplicates `input_history` by
///   `==` on the stored string, so if the old spelling remained, navigating to the same place
///   would push the new spelling as a separate item, leaving two items that look identical in
///   the address bar history. Items that became identical through the conversion are folded here
///   (the first one — the newer one — is kept). `history` only has its spelling aligned,
///   without changing the element count, so as not to break the position `current_index` points
///   at.
///
/// `pinned_folders` is not a target. `PinnedFolderManager::load_state` normalizes with
/// `from_string().to_canonical_url()` on load, so even if the old spelling is read it is aligned
/// to the new one and written back on the next save. Pane paths and tabs are only resolved with
/// `from_string` and are not used as equality keys, so they need no conversion either.
///
/// If an entry in the new spelling already exists (this can only happen through hand editing),
/// it is left as it is without rewriting. The explicitly written one wins, so that neither
/// setting is lost.
fn strip_empty_sftp_user_from_keys(value: &mut toml::Value) {
    if let Some(table) = value.get_mut("folder_views").and_then(|v| v.as_table_mut()) {
        let renames: Vec<(String, String)> = table
            .keys()
            .filter_map(|key| strip_empty_sftp_user(key).map(|new| (key.clone(), new)))
            .filter(|(_, new)| !table.contains_key(new))
            .collect();
        for (old, new) in renames {
            if let Some(entry) = table.remove(&old) {
                table.insert(new, entry);
            }
        }
    }

    if let Some(array) = value
        .get_mut("registered_folders")
        .and_then(|v| v.as_array_mut())
    {
        let existing: Vec<String> = array
            .iter()
            .filter_map(|entry| entry.get("path").and_then(|p| p.as_str()))
            .map(str::to_string)
            .collect();
        for entry in array.iter_mut() {
            let Some(table) = entry.as_table_mut() else {
                continue;
            };
            let Some(new) = table
                .get("path")
                .and_then(|p| p.as_str())
                .and_then(strip_empty_sftp_user)
            else {
                continue;
            };
            if existing.iter().any(|p| p == &new) {
                continue;
            }
            table.insert("path".to_string(), toml::Value::String(new));
        }
    }

    // The address bar input history (newest first). Items that became identical after the
    // conversion keep only the first.
    if let Some(array) = history_array(value, "input_history") {
        let mut converted: Vec<toml::Value> = Vec::with_capacity(array.len());
        let mut seen: Vec<String> = Vec::new();
        for entry in array.iter() {
            let Some(url) = entry.as_str() else {
                converted.push(entry.clone());
                continue;
            };
            let url = strip_empty_sftp_user(url).unwrap_or_else(|| url.to_string());
            if seen.iter().any(|p| p == &url) {
                continue;
            }
            seen.push(url.clone());
            converted.push(toml::Value::String(url));
        }
        *array = converted;
    }

    // The Back / Forward history. `current_index` points at a position, so no element is dropped.
    if let Some(array) = history_array(value, "history") {
        for entry in array.iter_mut() {
            let Some(new) = entry.as_str().and_then(strip_empty_sftp_user) else {
                continue;
            };
            *entry = toml::Value::String(new);
        }
    }
}

/// Extracts the string array under the `[history]` table. `None` if it is missing.
fn history_array<'a>(value: &'a mut toml::Value, key: &str) -> Option<&'a mut Vec<toml::Value>> {
    value
        .get_mut("history")
        .and_then(|history| history.get_mut(key))
        .and_then(|entries| entries.as_array_mut())
}

/// Drops the `@` from `sftp://@host:port/path` (the old canonical URL with an empty user).
/// `None` if it is not a target. `sftp://user@host:…` passes through because the prefix does not
/// match.
fn strip_empty_sftp_user(url: &str) -> Option<String> {
    url.strip_prefix("sftp://@")
        .map(|rest| format!("sftp://{}", rest))
}

/// Converts a raw TOML value of version `from` to the current schema.
///
/// Walks `MIGRATIONS` in order, applies the step whose `from` matches the current version, and
/// advances the version one step at a time. Finally it updates the top-level `version` field to
/// the version actually reached. The return value is the version reached
/// (`CURRENT_CONFIG_VERSION` as long as the chain is contiguous).
///
/// If `from` is greater than `CURRENT_CONFIG_VERSION` (saved by a future version), nothing is
/// converted and `version` is not rewritten either. On the premise that new fields are absorbed
/// by `Option`/`#[serde(default)]`, deserialization is attempted as is.
pub fn migrate(value: &mut toml::Value, from: u32) -> u32 {
    if from >= CURRENT_CONFIG_VERSION {
        return from;
    }

    let mut current = from;
    // Walk the chain in order, applying the step whose from matches the current version and
    // advancing one step at a time. MIGRATIONS is assumed to be contiguous over
    // 0..CURRENT_CONFIG_VERSION.
    for migration in MIGRATIONS {
        if migration.from == current {
            (migration.apply)(value);
            current = migration.to;
        }
    }

    // Update the version field to the version actually reached.
    if let Some(table) = value.as_table_mut() {
        table.insert("version".to_string(), toml::Value::Integer(current as i64));
    }

    current
}

/// Reads the top-level `version` from a raw TOML value. 0 if it is missing or not an integer.
pub fn read_version(value: &toml::Value) -> u32 {
    value
        .get("version")
        .and_then(|v| v.as_integer())
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_read_version_missing_is_zero() {
        let value: toml::Value = toml::from_str("[window]\nwidth = 800").unwrap();
        assert_eq!(read_version(&value), 0);
    }

    #[test]
    fn test_read_version_present() {
        let value: toml::Value = toml::from_str("version = 1\n[window]\nwidth = 800").unwrap();
        assert_eq!(read_version(&value), 1);
    }

    #[test]
    fn test_migrate_v0_sets_current_version() {
        // A file with no version (v0) is lifted to the current version.
        let mut value: toml::Value = toml::from_str("[window]\nwidth = 800").unwrap();
        let reached = migrate(&mut value, 0);
        assert_eq!(reached, CURRENT_CONFIG_VERSION);
        assert_eq!(read_version(&value), CURRENT_CONFIG_VERSION);
    }

    #[test]
    fn test_migrate_already_current_is_noop() {
        let mut value: toml::Value = toml::from_str(&format!(
            "version = {CURRENT_CONFIG_VERSION}\n[window]\nwidth = 800"
        ))
        .unwrap();
        let reached = migrate(&mut value, CURRENT_CONFIG_VERSION);
        assert_eq!(reached, CURRENT_CONFIG_VERSION);
        assert_eq!(read_version(&value), CURRENT_CONFIG_VERSION);
    }

    #[test]
    fn test_migrations_chain_is_contiguous() {
        // In MIGRATIONS, from/to must be contiguous, advancing by 1 from 0 up to
        // CURRENT_CONFIG_VERSION. If CURRENT_CONFIG_VERSION is raised but the corresponding
        // migration is forgotten, an existing versionless config would skip the later
        // migrations.
        let mut expected = 0;
        for m in MIGRATIONS {
            assert_eq!(
                m.from, expected,
                "the migration `from` values are not contiguous"
            );
            assert_eq!(
                m.to,
                expected + 1,
                "a migration must advance one version at a time"
            );
            expected = m.to;
        }
        assert_eq!(
            expected, CURRENT_CONFIG_VERSION,
            "MIGRATIONS must reach CURRENT_CONFIG_VERSION"
        );
    }

    /// The empty-user `@` is dropped from the keys of `folder_views` (which
    /// `AppConfig::folder_view` looks up by raw key), and the value (the view settings) moves
    /// over as is.
    #[test]
    fn test_migrate_v1_to_v2_rewrites_folder_views_key() {
        let mut value: toml::Value = toml::from_str(
            "version = 1\n\
             [folder_views.\"sftp://@example.com:22/home\"]\n\
             sort_role = \"size\"\n\
             sort_descending = true\n",
        )
        .unwrap();
        migrate(&mut value, 1);

        let views = value["folder_views"].as_table().unwrap();
        assert!(
            !views.contains_key("sftp://@example.com:22/home"),
            "the old key remains"
        );
        let entry = views
            .get("sftp://example.com:22/home")
            .expect("did not move to the new key");
        assert_eq!(entry["sort_role"].as_str(), Some("size"));
        assert_eq!(entry["sort_descending"].as_bool(), Some(true));
    }

    /// SFTP with a user name and other schemes are not rewrite targets. This pins that only
    /// entries matching the `sftp://@` prefix are touched.
    #[test]
    fn test_migrate_v1_to_v2_leaves_other_keys_untouched() {
        let mut value: toml::Value = toml::from_str(
            "version = 1\n\
             [folder_views.\"sftp://alice@example.com:22/home\"]\n\
             sort_role = \"name\"\n\
             [folder_views.\"ftp://example.com:21/pub\"]\n\
             sort_role = \"date\"\n\
             [folder_views.\"file:///C:/work\"]\n\
             sort_role = \"size\"\n",
        )
        .unwrap();
        migrate(&mut value, 1);

        let views = value["folder_views"].as_table().unwrap();
        assert!(views.contains_key("sftp://alice@example.com:22/home"));
        assert!(views.contains_key("ftp://example.com:21/pub"));
        assert!(views.contains_key("file:///C:/work"));
        assert_eq!(views.len(), 3);
    }

    /// Registered folders are toggled / removed by comparing `path` by equality, so `path` is
    /// rewritten too. Other fields of the same entry, such as the label, are preserved.
    #[test]
    fn test_migrate_v1_to_v2_rewrites_registered_folder_path() {
        let mut value: toml::Value = toml::from_str(
            "version = 1\n\
             registered_folders = [\n\
             { path = \"sftp://@example.com:22/srv\", label = \"配布\" },\n\
             { path = \"sftp://bob@example.com:22/srv\" },\n\
             ]\n",
        )
        .unwrap();
        migrate(&mut value, 1);

        let folders = value["registered_folders"].as_array().unwrap();
        assert_eq!(
            folders[0]["path"].as_str(),
            Some("sftp://example.com:22/srv")
        );
        assert_eq!(folders[0]["label"].as_str(), Some("配布"));
        // The one with a user name passes through.
        assert_eq!(
            folders[1]["path"].as_str(),
            Some("sftp://bob@example.com:22/srv")
        );
    }

    /// If the new spelling already exists (this can only happen through hand editing), nothing is
    /// rewritten and both are kept.
    #[test]
    fn test_migrate_v1_to_v2_keeps_both_on_collision() {
        let mut value: toml::Value = toml::from_str(
            "version = 1\n\
             [folder_views.\"sftp://@example.com:22/home\"]\n\
             sort_role = \"size\"\n\
             [folder_views.\"sftp://example.com:22/home\"]\n\
             sort_role = \"name\"\n",
        )
        .unwrap();
        migrate(&mut value, 1);

        let views = value["folder_views"].as_table().unwrap();
        assert_eq!(
            views["sftp://@example.com:22/home"]["sort_role"].as_str(),
            Some("size"),
            "the old key was discarded"
        );
        assert_eq!(
            views["sftp://example.com:22/home"]["sort_role"].as_str(),
            Some("name"),
            "the existing new key was overwritten"
        );
    }

    /// The address bar input history is rewritten too. `HistoryManager::add_history`
    /// deduplicates the stored string by `==`, so if the old spelling remained, navigating to the
    /// same place would push the new spelling as a separate item, leaving two items that look
    /// identical.
    #[test]
    fn test_migrate_v1_to_v2_rewrites_input_history() {
        let mut value: toml::Value = toml::from_str(
            "version = 1\n\
             [history]\n\
             current_index = 0\n\
             history = []\n\
             input_history = [\n\
             \"file:///C:/work\",\n\
             \"sftp://@example.com:22/home\",\n\
             \"sftp://alice@example.com:22/home\",\n\
             ]\n",
        )
        .unwrap();
        migrate(&mut value, 1);

        let input = value["history"]["input_history"].as_array().unwrap();
        let urls: Vec<&str> = input.iter().filter_map(|v| v.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "file:///C:/work",
                "sftp://example.com:22/home",
                "sftp://alice@example.com:22/home",
            ]
        );
    }

    /// Input history that became duplicated as a result of the conversion is folded, keeping only
    /// the first (newer) one.
    #[test]
    fn test_migrate_v1_to_v2_dedups_input_history_after_rewrite() {
        let mut value: toml::Value = toml::from_str(
            "version = 1\n\
             [history]\n\
             current_index = 0\n\
             history = []\n\
             input_history = [\n\
             \"sftp://example.com:22/home\",\n\
             \"file:///C:/work\",\n\
             \"sftp://@example.com:22/home\",\n\
             ]\n",
        )
        .unwrap();
        migrate(&mut value, 1);

        let input = value["history"]["input_history"].as_array().unwrap();
        let urls: Vec<&str> = input.iter().filter_map(|v| v.as_str()).collect();
        assert_eq!(urls, vec!["sftp://example.com:22/home", "file:///C:/work"]);
    }

    /// The Back / Forward history has `current_index` pointing at a position, so only the
    /// spelling is aligned and no element is dropped (folding would make the index point at a
    /// different place).
    #[test]
    fn test_migrate_v1_to_v2_keeps_navigation_history_positions() {
        let mut value: toml::Value = toml::from_str(
            "version = 1\n\
             [history]\n\
             current_index = 2\n\
             input_history = []\n\
             history = [\n\
             \"sftp://@example.com:22/home\",\n\
             \"file:///C:/work\",\n\
             \"sftp://@example.com:22/home\",\n\
             ]\n",
        )
        .unwrap();
        migrate(&mut value, 1);

        let history = value["history"]["history"].as_array().unwrap();
        let urls: Vec<&str> = history.iter().filter_map(|v| v.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "sftp://example.com:22/home",
                "file:///C:/work",
                "sftp://example.com:22/home",
            ]
        );
        assert_eq!(value["history"]["current_index"].as_integer(), Some(2));
    }

    /// A versionless (v0) config also walks the chain v0→v1→v2, and the v1→v2 conversion is
    /// applied (skipping a step would leave the old key).
    #[test]
    fn test_migrate_v0_applies_v2_rewrite() {
        let mut value: toml::Value = toml::from_str(
            "[folder_views.\"sftp://@example.com:22/home\"]\n\
             sort_role = \"size\"\n",
        )
        .unwrap();
        let reached = migrate(&mut value, 0);

        assert_eq!(reached, CURRENT_CONFIG_VERSION);
        let views = value["folder_views"].as_table().unwrap();
        assert!(views.contains_key("sftp://example.com:22/home"));
        assert!(!views.contains_key("sftp://@example.com:22/home"));
    }

    #[test]
    fn test_migrate_future_version_left_untouched() {
        // A file saved by a future version is left as it is, without conversion.
        let future = CURRENT_CONFIG_VERSION + 5;
        let mut value: toml::Value =
            toml::from_str(&format!("version = {future}\n[window]\nwidth = 800")).unwrap();
        let reached = migrate(&mut value, future);
        assert_eq!(reached, future);
        assert_eq!(read_version(&value), future);
    }
}
