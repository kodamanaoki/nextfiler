//! `config.toml` のキーを `section.key` の形で読み書きする（#2809「詳細設定 › 設定一覧」）。
//!
//! 一覧は [`AppConfig`] を TOML の値へ写し、ドット区切りのキーで 1 つの値を差し替えてから
//! [`AppConfig`] へ戻す。**戻せることが保存前の検証**になる——型の合わない値は `try_into` が
//! 弾く。
//!
//! ただし serde は知らないキーを黙って捨てる（`AppConfig` は `deny_unknown_fields` を付けない。
//! 古い・新しい config を読めるようにするため）。キーの綴りを誤っても `try_into` は成功し、
//! 書いたはずの値が消えるだけになる。そこで戻した結果をもう一度写し、**値がそのまま残って
//! いること**まで確かめる（[`KeyValueError::Dropped`]）。

use super::AppConfig;

/// [`set`] が値を受け付けなかった理由。
#[derive(Debug, Clone, PartialEq)]
pub enum KeyValueError {
    /// キーが空、または空の区切りを含む（`a..b`）。
    InvalidKey,
    /// キーの途中の段が表ではない（`network.reachability_timeout_ms.x` のように値の下を指した）。
    NotATable(String),
    /// [`AppConfig`] を TOML の値へ写せなかった。
    Serialize(String),
    /// 差し替えた結果を [`AppConfig`] へ戻せなかった（型が合わないなど）。原文は serde の文面。
    Deserialize(String),
    /// 戻せたが値が残らなかった——`AppConfig` が知らないキーか、解釈の途中で捨てられた。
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

/// `config` を TOML の値（ルートは表）へ写す。
pub fn to_value(config: &AppConfig) -> Result<toml::Value, KeyValueError> {
    toml::Value::try_from(config).map_err(|e| KeyValueError::Serialize(e.to_string()))
}

/// ドット区切りの `key` が指す値。途中の段が無い・表でないときは `None`。
pub fn get<'a>(root: &'a toml::Value, key: &str) -> Option<&'a toml::Value> {
    key.split('.')
        .try_fold(root, |value, segment| value.as_table()?.get(segment))
}

/// `config` の `key` を `value` に差し替えた [`AppConfig`] を返す。`None` はキーを取り除く
/// （＝未設定に戻す。既定値はアクセサーが決める）。
///
/// 往復は TOML を経由するので、**TOML に書かれないフィールドは戻り値で `None` になる**
/// （`#[serde(skip_serializing)]` の `google_drive.client_secret` / `box.client_secret`。どちらも
/// DPAPI 側が持つ値で、保存する TOML にも元から出ない）。戻り値を保存以外に使うときは注意。
///
/// 取り除いた結果、途中の表が空になっても表は残す——空の `[network]` は `None` の節と同じに
/// 読める（各節の struct は `Default`）ので害が無く、残した方が他のキーの並びを動かさない。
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
            // 取り除く対象の親が無い＝もともと未設定。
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
        .expect("数値は受け付ける");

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

    /// 綴りを誤ったキーは serde が黙って捨てる。`try_into` の成功だけを見ると、書いたはずの
    /// 値が消えたまま保存される。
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

        let updated = set(&config, TIMEOUT, None).expect("取り除ける");
        assert_eq!(
            updated
                .network
                .as_ref()
                .and_then(|n| n.reachability_timeout_ms),
            None
        );

        // 節ごと無いキーを取り除くのは何もしない。
        let untouched = set(&AppConfig::default(), TIMEOUT, None).expect("未設定のまま");
        assert!(untouched.network.is_none());
    }

    /// 1 つのキーの差し替えで、ほかの節（独自の `deserialize_with` を通るものを含む）が
    /// 落ちない。落ちると一覧で 1 か所直しただけで登録フォルダーが消える。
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
