//! Reads and writes `config.toml` keys in the form `section.key` (#2809 "Advanced settings ›
//! Settings list").
//!
//! The list maps [`AppConfig`] to a TOML value, replaces one value by a dot-separated key, and
//! converts the result back into [`AppConfig`]. **Being able to convert it back is the validation
//! before saving** — `try_into` rejects a value whose type does not fit.
//!
//! However, serde silently drops keys it does not know (`AppConfig` does not carry
//! `deny_unknown_fields`, so that older and newer configs can be read). Even with a misspelled
//! key, `try_into` succeeds and the value that was supposed to be written just disappears. So the
//! converted result is mapped once more, and the check goes as far as confirming **that the value
//! is still there unchanged** ([`KeyValueError::Dropped`]).

use super::AppConfig;

/// The reason [`set`] did not accept a value.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyValueError {
    /// The key is empty or contains an empty segment (`a..b`).
    InvalidKey,
    /// An intermediate segment of the key is not a table (it pointed below a value, as in
    /// `network.reachability_timeout_ms.x`).
    NotATable(String),
    /// [`AppConfig`] could not be mapped to a TOML value.
    Serialize(String),
    /// The replaced result could not be converted back into [`AppConfig`] (a type mismatch, for
    /// example). The message is serde's own text.
    Deserialize(String),
    /// The conversion back succeeded but the value did not stay — `AppConfig` does not know the
    /// key, or it was dropped part-way through interpretation.
    Dropped,
}

impl std::fmt::Display for KeyValueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidKey => write!(f, "invalid key"),
            Self::NotATable(prefix) => write!(f, "'{prefix}' is not a table"),
            Self::Serialize(e) | Self::Deserialize(e) => write!(f, "{e}"),
            Self::Dropped => write!(f, "the value was not kept"),
        }
    }
}

impl std::error::Error for KeyValueError {}

/// Maps `config` to a TOML value (the root is a table).
pub fn to_value(config: &AppConfig) -> Result<toml::Value, KeyValueError> {
    toml::Value::try_from(config).map_err(|e| KeyValueError::Serialize(e.to_string()))
}

/// The value that the dot-separated `key` points to. `None` when an intermediate segment is
/// missing or is not a table.
pub fn get<'a>(root: &'a toml::Value, key: &str) -> Option<&'a toml::Value> {
    key.split('.')
        .try_fold(root, |value, segment| value.as_table()?.get(segment))
}

/// Returns the [`AppConfig`] with `key` of `config` replaced by `value`. `None` removes the key
/// (i.e. returns it to unset; the accessor decides the default value).
///
/// The round trip goes through TOML, so a field that serde does not write (`#[serde(skip)]`, or a
/// `skip_serializing_if` that fires, such as `None`) comes back as its default. A set
/// `google_drive.client_secret` / `box.client_secret` survives the round trip (it is written while
/// the plain text is still kept in the toml, see `dpapi_secret_store`).
///
/// Even if removing a key leaves an intermediate table empty, the table is kept — an empty
/// `[network]` reads the same as a `None` section (each section's struct is `Default`), so it does
/// no harm, and keeping it does not shift the order of the other keys.
pub fn set(
    config: &AppConfig,
    key: &str,
    value: Option<toml::Value>,
) -> Result<AppConfig, KeyValueError> {
    let segments: Vec<&str> = key.split('.').collect();
    if segments.iter().any(|s| s.is_empty()) {
        return Err(KeyValueError::InvalidKey);
    }
    let (leaf, parents) = segments.split_last().ok_or(KeyValueError::InvalidKey)?;

    let mut root = to_value(config)?;
    let mut table = root
        .as_table_mut()
        .ok_or_else(|| KeyValueError::NotATable(String::new()))?;
    for (depth, segment) in parents.iter().enumerate() {
        if value.is_none() && !table.contains_key(*segment) {
            // The parent of the key to remove is missing, i.e. it was unset to begin with.
            return Ok(config.clone());
        }
        let entry = table
            .entry(segment.to_string())
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
        table = entry
            .as_table_mut()
            .ok_or_else(|| KeyValueError::NotATable(segments[..=depth].join(".")))?;
    }
    match &value {
        Some(v) => {
            table.insert(leaf.to_string(), v.clone());
        }
        None => {
            table.remove(*leaf);
        }
    }

    let updated: AppConfig = root
        .try_into()
        .map_err(|e: toml::de::Error| KeyValueError::Deserialize(e.message().to_string()))?;

    let written = to_value(&updated)?;
    if get(&written, key) != value.as_ref() {
        return Err(KeyValueError::Dropped);
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{NetworkConfig, RegisteredFolder};

    const TIMEOUT: &str = "network.reachability_timeout_ms";

    #[test]
    fn set_then_get_round_trips() {
        let updated = set(
            &AppConfig::default(),
            TIMEOUT,
            Some(toml::Value::Integer(1500)),
        )
        .expect("a number is accepted");

        assert_eq!(
            updated
                .network
                .as_ref()
                .and_then(|n| n.reachability_timeout_ms),
            Some(1500)
        );
        assert_eq!(
            get(&to_value(&updated).unwrap(), TIMEOUT),
            Some(&toml::Value::Integer(1500))
        );
    }

    /// The plain-text `client_secret` must survive the `AppConfig` -> TOML -> `AppConfig` round
    /// trip of [`set`]; it fails if the field stops being serialized (`skip_serializing`).
    #[test]
    fn test_set_keeps_client_secret_through_round_trip() {
        let config = AppConfig {
            google_drive: Some(crate::domain::config::GoogleDriveConfig {
                client_secret: Some("gd-plain".into()),
                ..Default::default()
            }),
            box_storage: Some(crate::domain::config::BoxConfig {
                client_secret: Some("box-plain".into()),
                ..Default::default()
            }),
            ..Default::default()
        };

        let updated = set(&config, TIMEOUT, Some(toml::Value::Integer(1500))).expect("accepted");

        assert_eq!(
            updated
                .google_drive
                .and_then(|g| g.client_secret)
                .as_deref(),
            Some("gd-plain")
        );
        assert_eq!(
            updated.box_storage.and_then(|b| b.client_secret).as_deref(),
            Some("box-plain")
        );
    }

    /// serde silently drops a misspelled key. If only the success of `try_into` is checked, the
    /// value that was supposed to be written is saved as gone.
    #[test]
    fn an_unknown_key_is_rejected() {
        assert_eq!(
            set(
                &AppConfig::default(),
                "network.reachability_timeout",
                Some(toml::Value::Integer(1500))
            )
            .unwrap_err(),
            KeyValueError::Dropped
        );
        assert_eq!(
            set(
                &AppConfig::default(),
                "no_such_section.key",
                Some(toml::Value::Boolean(true))
            )
            .unwrap_err(),
            KeyValueError::Dropped
        );
    }

    #[test]
    fn a_wrongly_typed_value_is_rejected() {
        let err = set(
            &AppConfig::default(),
            TIMEOUT,
            Some(toml::Value::String("abc".into())),
        )
        .unwrap_err();
        assert!(matches!(err, KeyValueError::Deserialize(_)), "{err:?}");
    }

    #[test]
    fn a_key_below_a_value_is_rejected() {
        let config = set(
            &AppConfig::default(),
            TIMEOUT,
            Some(toml::Value::Integer(1500)),
        )
        .unwrap();
        assert_eq!(
            set(
                &config,
                "network.reachability_timeout_ms.x",
                Some(toml::Value::Integer(1))
            )
            .unwrap_err(),
            KeyValueError::NotATable(TIMEOUT.to_string())
        );
        assert_eq!(
            set(&config, "network..x", None).unwrap_err(),
            KeyValueError::InvalidKey
        );
    }

    #[test]
    fn removing_a_key_restores_none() {
        let config = AppConfig {
            network: Some(NetworkConfig {
                reachability_timeout_ms: Some(1500),
            }),
            ..Default::default()
        };

        let updated = set(&config, TIMEOUT, None).expect("the key can be removed");
        assert_eq!(
            updated
                .network
                .as_ref()
                .and_then(|n| n.reachability_timeout_ms),
            None
        );

        // Removing a key whose whole section is missing does nothing.
        let untouched = set(&AppConfig::default(), TIMEOUT, None).expect("stays unset");
        assert!(untouched.network.is_none());
    }

    /// Replacing one key does not drop the other sections (including those that go through their
    /// own `deserialize_with`). If they were dropped, fixing a single place in the list would
    /// erase the bookmarks.
    #[test]
    fn other_sections_survive_a_set() {
        let config = AppConfig {
            language: Some("en".into()),
            registered_folders: Some(vec![RegisteredFolder {
                path: "C:\\work".into(),
                label: Some("work".into()),
                cascade: true,
                alias: Some("w".into()),
            }]),
            ..Default::default()
        };
        let before = to_value(&config).unwrap();

        let updated = set(&config, TIMEOUT, Some(toml::Value::Integer(1500))).unwrap();
        let mut after = to_value(&updated).unwrap();
        after.as_table_mut().unwrap().remove("network");

        assert_eq!(after, before);
    }
}
