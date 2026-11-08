//! The state under edit of the "All Settings" panel (pure logic that does not touch Win32).
//!
//! Edits are accumulated in [`ConfigDraft`], and when OK or Apply is pressed [`ConfigDraft::write`]
//! writes
//! **only the changed keys** to `config`. Keys that were not changed are not touched — touching
//! them could let the list overwrite hand-written values or the results of other panels.
//!
//! Keys that have a dedicated panel and arrays of tables are read-only ([`is_read_only`]). A
//! dedicated panel writes back its own value from the time it was opened when OK or Apply is
//! pressed, so anything written from the list would vanish. The list writes only keys that have no dedicated
//! panel, so it does not depend on the order in which the panels are scanned.

use std::collections::BTreeMap;

use crate::domain::config::{AppConfig, key_value};

use super::super::CATEGORIES;
use super::super::config_catalog::{self, CATALOG, ConfigKeySpec, KeyKind};

/// The current state of a key (the "State" column of the list).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Not set (the default takes effect).
    Default,
    /// Written in the config.
    Set,
    /// Edited in this dialog (not saved yet).
    Edited,
}

/// The reason an input was not accepted. [`message`](Self::message) builds the user-facing text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reject {
    /// Cannot be read as an integer.
    NotANumber,
    /// An integer, but out of range.
    OutOfRange { min: i64, max: i64 },
    /// A value that is not among the candidates.
    NotACandidate,
    /// A read-only key (a key with a dedicated panel, an array of tables).
    ReadOnly,
    /// Cannot be read as a TOML value. The original text is the TOML parser's message.
    BadLiteral(String),
    /// Could not be put back into the settings, e.g. because the type does not match. The
    /// original text is serde's message.
    Rejected(String),
    /// It was put back but no value remained (an unknown key).
    Dropped,
    /// Accepted, but a value that the interpreting side silently drops to the default.
    FallsBackToDefault,
}

impl Reject {
    pub fn message(&self) -> String {
        match self {
            Self::NotANumber => crate::fl!("settings-config-list-reject-number"),
            Self::OutOfRange { min, max } => crate::fl!(
                "settings-config-list-reject-range",
                min = min.to_string(),
                max = max.to_string()
            ),
            Self::NotACandidate => crate::fl!("settings-config-list-reject-candidate"),
            Self::ReadOnly => crate::fl!("settings-config-list-reject-read-only"),
            Self::BadLiteral(reason) => {
                crate::fl!(
                    "settings-config-list-reject-literal",
                    reason = reason.clone()
                )
            }
            Self::Rejected(reason) => {
                crate::fl!(
                    "settings-config-list-reject-invalid",
                    reason = reason.clone()
                )
            }
            Self::Dropped => crate::fl!("settings-config-list-reject-dropped"),
            Self::FallsBackToDefault => crate::fl!("settings-config-list-reject-ignored"),
        }
    }
}

/// Whether it is read-only. The keys a dedicated panel writes, and arrays of tables.
pub fn is_read_only(spec: &ConfigKeySpec) -> bool {
    spec.owner.is_some() || spec.kind == KeyKind::TableArray
}

/// The candidates listed in the combo box (Bool / Enum). Anything else is `None` (edited in the
/// input field).
pub fn candidates(spec: &ConfigKeySpec) -> Option<Vec<&'static str>> {
    match spec.kind {
        KeyKind::Bool => Some(vec!["true", "false"]),
        KeyKind::Enum(variants) => Some(variants.to_vec()),
        _ => None,
    }
}

/// Turns the string of the input field into a value of the kind of `spec`, including the range and
/// candidate checks.
pub fn parse_input(spec: &ConfigKeySpec, text: &str) -> Result<toml::Value, Reject> {
    match spec.kind {
        KeyKind::Bool => match text {
            "true" => Ok(toml::Value::Boolean(true)),
            "false" => Ok(toml::Value::Boolean(false)),
            _ => Err(Reject::NotACandidate),
        },
        KeyKind::Enum(variants) => {
            if variants.contains(&text) {
                Ok(toml::Value::String(text.to_string()))
            } else {
                Err(Reject::NotACandidate)
            }
        }
        KeyKind::Int { min, max } => {
            let number: i64 = text.trim().parse().map_err(|_| Reject::NotANumber)?;
            if (min..=max).contains(&number) {
                Ok(toml::Value::Integer(number))
            } else {
                Err(Reject::OutOfRange { min, max })
            }
        }
        KeyKind::Str => Ok(toml::Value::String(text.to_string())),
        KeyKind::Literal => {
            let table: toml::Table = toml::from_str(&format!("v = {text}"))
                .map_err(|e| Reject::BadLiteral(e.message().to_string()))?;
            // Input containing a line break could add another key outside `v`. Only a single value
            // is accepted.
            match (table.len(), table.get("v")) {
                (1, Some(value)) => Ok(value.clone()),
                _ => Err(Reject::BadLiteral(String::new())),
            }
        }
        KeyKind::TableArray => Err(Reject::ReadOnly),
    }
}

/// Turns the string of the input field into the value passed to [`ConfigDraft::apply`]. For a
/// string key whose field is empty it is `None` (= [Reset to default]).
///
/// If an empty string were written as `key = ""`, the list would show the value column as empty
/// and it could not be told from unset. How the interpreting side reads an empty value differs per
/// key (`dropbox.client_id` was used as empty and broke until #2819), so if the write side falls to
/// unset, things stay safe even as such keys increase. An unset string key opens with an empty
/// field, so merely typing and erasing also gets here.
pub fn parse_edit(spec: &ConfigKeySpec, text: &str) -> Result<Option<toml::Value>, Reject> {
    if spec.kind == KeyKind::Str && text.is_empty() {
        return Ok(None);
    }
    parse_input(spec, text).map(Some)
}

/// The canonical string of the entered value (the form matched against
/// `ConfigKeySpec::effective`).
fn canonical(value: &toml::Value) -> Option<String> {
    match value {
        toml::Value::Boolean(b) => Some(b.to_string()),
        toml::Value::Integer(i) => Some(i.to_string()),
        toml::Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// The display of a value. A string is the plain string without quotes, an array of tables is the
/// count, and anything else is the TOML inline notation.
fn format_value(spec: &ConfigKeySpec, value: &toml::Value) -> String {
    match (spec.kind, value) {
        (KeyKind::TableArray, toml::Value::Array(items)) => {
            crate::fl!("settings-config-list-count", count = items.len())
        }
        (_, toml::Value::String(s)) => s.clone(),
        (_, other) => other.to_string(),
    }
}

/// The display when unset. A key whose default value is known gets it attached.
pub fn default_display(spec: &ConfigKeySpec) -> String {
    match spec.effective.map(|f| f(&AppConfig::default())) {
        Some(value) if !value.is_empty() => {
            crate::fl!("settings-config-list-default", value = value)
        }
        _ => crate::fl!("settings-config-list-unset"),
    }
}

/// The text of the hint field. The kind, range, candidates and default value, plus the reason if
/// it is read-only.
pub fn hint(spec: &ConfigKeySpec) -> String {
    let mut parts = vec![match spec.kind {
        KeyKind::Bool => crate::fl!("settings-config-list-kind-bool"),
        KeyKind::Int { min, max } => crate::fl!(
            "settings-config-list-kind-int",
            min = min.to_string(),
            max = max.to_string()
        ),
        KeyKind::Str => crate::fl!("settings-config-list-kind-str"),
        KeyKind::Enum(variants) => {
            crate::fl!(
                "settings-config-list-kind-enum",
                values = variants.join(", ")
            )
        }
        KeyKind::Literal => crate::fl!("settings-config-list-kind-literal"),
        KeyKind::TableArray => crate::fl!("settings-config-list-kind-table"),
    }];
    if spec.kind != KeyKind::TableArray {
        parts.push(default_display(spec));
    }
    if let Some(owner) = spec.owner {
        let name = CATEGORIES
            .iter()
            .find(|c| c.id == owner)
            .map(|c| crate::infrastructure::i18n::tr(c.i18n_key))
            .unwrap_or_else(|| owner.to_string());
        parts.push(crate::fl!(
            "settings-config-list-hint-owner",
            category = name
        ));
    } else if spec.kind == KeyKind::TableArray {
        parts.push(crate::fl!("settings-config-list-hint-table"));
    }
    parts.join("  ")
}

/// The settings under edit. `base` is the config from the time it was opened.
pub struct ConfigDraft {
    base: AppConfig,
    /// `base` mapped into a TOML value (used for display and for the "unchanged?" comparison).
    base_value: toml::Value,
    /// The edited keys and values. `None` means "reset to unset".
    dirty: BTreeMap<&'static str, Option<toml::Value>>,
}

impl ConfigDraft {
    pub fn new(base: AppConfig) -> Self {
        let base_value = key_value::to_value(&base).unwrap_or_else(|e| {
            log::warn!("All Settings: could not map the settings to TOML: {e}");
            toml::Value::Table(toml::map::Map::new())
        });
        Self {
            base,
            base_value,
            dirty: BTreeMap::new(),
        }
    }

    /// Takes the config that was just saved as the new base and drops the edits (they are in the
    /// file now). A value put back to the one from before the save is an edit again (Apply keeps
    /// the dialog open, #3003).
    pub fn rebase(&mut self, saved: AppConfig) {
        *self = Self::new(saved);
    }

    /// The rows narrowed by a partial match on the key (case-insensitive). The order is that of
    /// [`CATALOG`].
    pub fn rows(&self, filter: &str) -> Vec<&'static ConfigKeySpec> {
        let needle = filter.trim().to_lowercase();
        CATALOG
            .iter()
            .filter(|spec| needle.is_empty() || spec.key.to_lowercase().contains(&needle))
            .collect()
    }

    /// The value currently set (the edited value if under edit). Unset is `None`.
    pub fn current_value(&self, spec: &ConfigKeySpec) -> Option<toml::Value> {
        match self.dirty.get(spec.key) {
            Some(edited) => edited.clone(),
            None => key_value::get(&self.base_value, spec.key).cloned(),
        }
    }

    pub fn display_value(&self, spec: &ConfigKeySpec) -> String {
        match self.current_value(spec) {
            Some(value) => format_value(spec, &value),
            None => default_display(spec),
        }
    }

    pub fn state(&self, spec: &ConfigKeySpec) -> State {
        if self.dirty.contains_key(spec.key) {
            State::Edited
        } else if key_value::get(&self.base_value, spec.key).is_some() {
            State::Set
        } else {
            State::Default
        }
    }

    /// The settings with all the edits applied to `base`.
    fn working(&self) -> AppConfig {
        let mut config = self.base.clone();
        self.write_into(&mut config);
        config
    }

    fn write_into(&self, config: &mut AppConfig) {
        for (key, value) in &self.dirty {
            match key_value::set(config, key, value.clone()) {
                Ok(updated) => *config = updated,
                Err(e) => log::warn!("All Settings: could not write '{key}': {e}"),
            }
        }
    }

    /// Sets `key` to `value` (`None` means unset). If validation fails, nothing is changed.
    pub fn apply(&mut self, key: &str, value: Option<toml::Value>) -> Result<(), Reject> {
        let spec = config_catalog::find(key)
            .ok_or_else(|| Reject::Rejected(format!("unknown key '{key}'")))?;
        if is_read_only(spec) {
            return Err(Reject::ReadOnly);
        }

        let updated =
            key_value::set(&self.working(), spec.key, value.clone()).map_err(|e| match e {
                key_value::KeyValueError::Dropped => Reject::Dropped,
                other => Reject::Rejected(other.to_string()),
            })?;

        // Even if it is accepted, the interpreting side may silently drop the value to the default
        // (e.g. a separator that is not 1 character). The screen would keep the entered value while
        // it has no effect, so it is rejected when the effective value differs from the input.
        if let (Some(effective), Some(wanted)) =
            (spec.effective, value.as_ref().and_then(canonical))
            && effective(&updated) != wanted
        {
            return Err(Reject::FallsBackToDefault);
        }

        // Even if the same value as the default is put into an unset key, it is not made an
        // explicit value. If it were written, only that key would stop following a future change
        // of the default. The combo opens with the default selected when unset, so merely pressing
        // [Set] without changing anything causes this.
        if let (Some(effective), Some(wanted)) =
            (spec.effective, value.as_ref().and_then(canonical))
            && self.current_value(spec).is_none()
            && effective(&self.working()) == wanted
        {
            return Ok(());
        }

        if value.as_ref() == key_value::get(&self.base_value, spec.key) {
            self.dirty.remove(spec.key);
        } else {
            self.dirty.insert(spec.key, value);
        }
        Ok(())
    }

    /// Writes only the edited keys to `config`. With no edits, nothing happens.
    pub fn write(&self, config: &mut AppConfig) {
        if self.dirty.is_empty() {
            return;
        }
        self.write_into(config);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::key_value::{get, to_value};

    const TIMEOUT: &str = "network.reachability_timeout_ms";

    fn spec(key: &str) -> &'static ConfigKeySpec {
        config_catalog::find(key).unwrap_or_else(|| panic!("'{key}' is not in the catalog"))
    }

    fn int(n: i64) -> Option<toml::Value> {
        Some(toml::Value::Integer(n))
    }

    /// Emptying the field of a string key and applying it returns the key to unset instead of
    /// `key = ""`. The interpreting side of `dropbox.client_id` reads empty the same as unset since
    /// #2819 (not configured since #2821), but the write side does not rely on the interpreting
    /// side and falls to unset.
    #[test]
    fn an_empty_string_input_resets_instead_of_writing_empty() {
        const KEY: &str = "dropbox.client_id";
        assert_eq!(parse_edit(spec(KEY), ""), Ok(None));
        assert_eq!(
            parse_edit(spec(KEY), "id"),
            Ok(Some(toml::Value::String("id".into())))
        );
        // A blank for a non-string key is rejected by the type check as before.
        assert_eq!(parse_edit(spec(TIMEOUT), ""), Err(Reject::NotANumber));

        let base = key_value::set(
            &AppConfig::default(),
            KEY,
            Some(toml::Value::String("id".into())),
        )
        .unwrap();
        let mut draft = ConfigDraft::new(base.clone());
        draft
            .apply(KEY, parse_edit(spec(KEY), "").unwrap())
            .unwrap();
        let mut config = base;
        draft.write(&mut config);
        assert_eq!(get(&to_value(&config).unwrap(), KEY), None);
    }

    /// Applying the same value as the default to an unset key does not write it as an explicit
    /// value (it would stop following a change of the default). The combo opens with the default
    /// selected when unset, so this happens if [Set] is pressed as it is.
    #[test]
    fn applying_the_default_to_an_unset_key_writes_nothing() {
        const KEY: &str = "keyboard_layout";
        let default = (spec(KEY).effective.unwrap())(&AppConfig::default());
        let mut draft = ConfigDraft::new(AppConfig::default());
        draft
            .apply(KEY, Some(toml::Value::String(default)))
            .unwrap();
        assert_eq!(draft.state(spec(KEY)), State::Default);

        let mut config = AppConfig::default();
        draft.write(&mut config);
        assert_eq!(get(&to_value(&config).unwrap(), KEY), None);
    }

    /// After a save the saved config is the base: the saved value is no longer an edit, and
    /// putting the old value back is one (Apply keeps the dialog open, #3003).
    #[test]
    fn rebasing_makes_the_old_value_an_edit() {
        let base = key_value::set(&AppConfig::default(), TIMEOUT, int(1000)).unwrap();
        let mut draft = ConfigDraft::new(base.clone());
        draft.apply(TIMEOUT, int(2000)).unwrap();
        let mut saved = base.clone();
        draft.write(&mut saved);
        assert_eq!(get(&to_value(&saved).unwrap(), TIMEOUT), int(2000).as_ref());

        draft.rebase(saved.clone());
        assert_eq!(draft.state(spec(TIMEOUT)), State::Set);
        let mut untouched = AppConfig::default();
        draft.write(&mut untouched);
        assert_eq!(
            to_value(&untouched).unwrap(),
            to_value(&AppConfig::default()).unwrap()
        );

        draft.apply(TIMEOUT, int(1000)).unwrap();
        assert_eq!(draft.state(spec(TIMEOUT)), State::Edited);
        let mut reverted = saved;
        draft.write(&mut reverted);
        assert_eq!(
            get(&to_value(&reverted).unwrap(), TIMEOUT),
            int(1000).as_ref()
        );
    }

    #[test]
    fn the_filter_matches_keys() {
        let draft = ConfigDraft::new(AppConfig::default());

        let network = draft.rows("network");
        assert!(!network.is_empty());
        assert!(network.iter().all(|s| s.key.contains("network")));
        assert!(network.iter().any(|s| s.key == TIMEOUT));

        assert_eq!(
            draft.rows("").len(),
            CATALOG.len(),
            "empty matches everything"
        );
        assert_eq!(
            draft.rows("  ").len(),
            CATALOG.len(),
            "whitespace only also matches everything"
        );
        assert_eq!(
            draft.rows("NETWORK").len(),
            network.len(),
            "case is ignored"
        );
        assert!(draft.rows("no-such-key-anywhere").is_empty());
    }

    #[test]
    fn nothing_is_written_without_an_edit() {
        let base = AppConfig {
            language: Some("en".into()),
            ..Default::default()
        };
        let draft = ConfigDraft::new(base.clone());
        let mut config = base;
        let before = to_value(&config).unwrap();

        draft.write(&mut config);
        assert_eq!(to_value(&config).unwrap(), before);
    }

    #[test]
    fn only_edited_keys_are_written() {
        let base = AppConfig {
            language: Some("en".into()),
            ..Default::default()
        };
        let mut draft = ConfigDraft::new(base.clone());
        draft
            .apply(TIMEOUT, int(1500))
            .expect("an integer in range");

        let mut config = base.clone();
        draft.write(&mut config);

        let mut before = to_value(&base).unwrap();
        let mut after = to_value(&config).unwrap();
        assert_eq!(get(&after, TIMEOUT), Some(&toml::Value::Integer(1500)));
        for value in [&mut before, &mut after] {
            value.as_table_mut().unwrap().remove("network");
        }
        assert_eq!(after, before, "other keys do not change");
    }

    #[test]
    fn a_rejected_value_is_not_written() {
        let mut draft = ConfigDraft::new(AppConfig::default());

        assert_eq!(parse_input(spec(TIMEOUT), "abc"), Err(Reject::NotANumber));
        assert!(matches!(
            parse_input(spec(TIMEOUT), "-1"),
            Err(Reject::OutOfRange { .. })
        ));
        assert_eq!(
            parse_input(spec("keyboard_layout"), "dvorak"),
            Err(Reject::NotACandidate)
        );
        // Even a value that passes the input check is rejected by apply if it cannot be put back
        // into the settings.
        assert!(
            draft
                .apply(TIMEOUT, Some(toml::Value::String("abc".into())))
                .is_err()
        );
        assert!(draft.apply("no_such_section.key", int(1)).is_err());

        let mut config = AppConfig::default();
        let before = to_value(&config).unwrap();
        draft.write(&mut config);
        assert_eq!(to_value(&config).unwrap(), before);
        assert_eq!(draft.state(spec(TIMEOUT)), State::Default);
    }

    #[test]
    fn read_only_keys_cannot_be_applied() {
        let mut draft = ConfigDraft::new(AppConfig::default());

        let owned = CATALOG
            .iter()
            .find(|s| s.owner.is_some() && s.kind != KeyKind::TableArray)
            .expect("a key with a dedicated panel");
        assert!(is_read_only(owned));
        assert_eq!(draft.apply(owned.key, None), Err(Reject::ReadOnly));

        let table = spec("batch_rename_presets");
        assert!(is_read_only(table));
        assert_eq!(
            draft.apply(table.key, Some(toml::Value::Array(Vec::new()))),
            Err(Reject::ReadOnly)
        );
        let owned_table = spec("open_rules");
        assert!(owned_table.owner.is_some() && is_read_only(owned_table));
        assert!(!is_read_only(spec(TIMEOUT)));
    }

    #[test]
    fn resetting_removes_the_key() {
        let base = AppConfig {
            network: Some(crate::domain::config::NetworkConfig {
                reachability_timeout_ms: Some(1500),
            }),
            ..Default::default()
        };
        let mut draft = ConfigDraft::new(base.clone());
        assert_eq!(draft.state(spec(TIMEOUT)), State::Set);

        draft.apply(TIMEOUT, None).expect("can be removed");
        assert_eq!(draft.state(spec(TIMEOUT)), State::Edited);

        let mut config = base;
        draft.write(&mut config);
        assert_eq!(get(&to_value(&config).unwrap(), TIMEOUT), None);
    }

    #[test]
    fn a_value_that_falls_back_to_the_default_is_rejected() {
        let mut draft = ConfigDraft::new(AppConfig::default());
        let key = "file_operations.flatten_separator";

        // The separator is a single character only. Two characters are silently dropped to the
        // default by the interpreting side.
        assert_eq!(
            draft.apply(key, Some(toml::Value::String("ab".into()))),
            Err(Reject::FallsBackToDefault)
        );
        assert_eq!(
            draft.state(spec(key)),
            State::Default,
            "a rejection leaves nothing behind"
        );
        // A single character passes.
        draft
            .apply(key, Some(toml::Value::String("+".into())))
            .expect("a single character is accepted");

        // A key without an effective value (whether it falls to the default cannot be measured)
        // passes.
        draft
            .apply(
                "theme.alternating_row_light",
                Some(toml::Value::String("#ffffff".into())),
            )
            .expect("a string without an effective value");
    }

    #[test]
    fn setting_back_to_the_base_value_drops_the_edit() {
        let mut draft = ConfigDraft::new(AppConfig::default());
        draft.apply(TIMEOUT, int(1500)).unwrap();
        assert_eq!(draft.state(spec(TIMEOUT)), State::Edited);

        // Resetting to unset is the same as the time it was opened (unset), i.e. no longer an edit.
        draft.apply(TIMEOUT, None).unwrap();
        assert_eq!(draft.state(spec(TIMEOUT)), State::Default);
        let mut config = AppConfig::default();
        draft.write(&mut config);
        assert!(config.network.is_none());
    }

    #[test]
    fn values_are_shown_as_plain_text() {
        crate::tests::i18n::init_i18n();
        let mut draft = ConfigDraft::new(AppConfig::default());
        draft.apply(TIMEOUT, int(1500)).unwrap();
        assert_eq!(draft.display_value(spec(TIMEOUT)), "1500");

        draft
            .apply(
                "theme.alternating_row_light",
                Some(toml::Value::String("#fff".into())),
            )
            .unwrap();
        assert_eq!(
            draft.display_value(spec("theme.alternating_row_light")),
            "#fff",
            "a string has no quotes"
        );

        let literal = parse_input(spec("preview.excludes"), r#"["a", "b"]"#).unwrap();
        assert_eq!(
            format_value(spec("preview.excludes"), &literal),
            r#"["a", "b"]"#
        );
        assert!(parse_input(spec("preview.excludes"), "[").is_err());
        assert!(
            parse_input(spec("preview.excludes"), "1\nw = 2").is_err(),
            "a key cannot be added outside the value"
        );
    }
}
