//! 「設定一覧」パネルの編集中の状態（Win32 に触れない純粋なロジック）。
//!
//! 編集は [`ConfigDraft`] に溜め、OK 押下時に [`ConfigDraft::write`] が**変えたキーだけ**を
//! `config` へ書く。変えていないキーには触れない——触れると、手書きの値や他パネルの結果を
//! 一覧が上書きしかねない。
//!
//! 専用パネルを持つキー・表の配列は読み取り専用（[`is_read_only`]）。専用パネルは OK のとき
//! 開いた時点の自分の値で書き戻すので、一覧から書いても消える。一覧が書くのは専用パネルの
//! 無いキーだけなので、パネルの走査順に依存しない。

use std::collections::BTreeMap;

use crate::domain::config::{AppConfig, key_value};

use super::super::CATEGORIES;
use super::super::config_catalog::{self, CATALOG, ConfigKeySpec, KeyKind};

/// キーの現在の状態（一覧の「状態」列）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// 設定されていない（既定が効く）。
    Default,
    /// config に書かれている。
    Set,
    /// このダイアログで編集した（まだ保存していない）。
    Edited,
}

/// 入力を受け付けなかった理由。[`message`](Self::message) が利用者向けの文面を作る。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reject {
    /// 整数として読めない。
    NotANumber,
    /// 整数だが範囲外。
    OutOfRange { min: i64, max: i64 },
    /// 候補にない値。
    NotACandidate,
    /// 読み取り専用のキー（専用パネルのあるキー・表の配列）。
    ReadOnly,
    /// TOML の値として読めない。原文は TOML パーサーの文面。
    BadLiteral(String),
    /// 型が合わないなど、設定へ戻せなかった。原文は serde の文面。
    Rejected(String),
    /// 戻せたが値が残らなかった（知らないキー）。
    Dropped,
    /// 受け付けるが、解釈の側が黙って既定へ落とす値。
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

/// 読み取り専用か。専用パネルが書くキーと表の配列。
pub fn is_read_only(spec: &ConfigKeySpec) -> bool {
    spec.owner.is_some() || spec.kind == KeyKind::TableArray
}

/// コンボボックスに並べる候補（Bool / Enum）。それ以外は `None`（入力欄で編集する）。
pub fn candidates(spec: &ConfigKeySpec) -> Option<Vec<&'static str>> {
    match spec.kind {
        KeyKind::Bool => Some(vec!["true", "false"]),
        KeyKind::Enum(variants) => Some(variants.to_vec()),
        _ => None,
    }
}

/// 入力欄の文字列を `spec` の種類の値にする。範囲・候補の検査まで。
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
            // 改行を含む入力は `v` の外へ別のキーを足せてしまう。値 1 つだけを受け付ける。
            match (table.len(), table.get("v")) {
                (1, Some(value)) => Ok(value.clone()),
                _ => Err(Reject::BadLiteral(String::new())),
            }
        }
        KeyKind::TableArray => Err(Reject::ReadOnly),
    }
}

/// 入力欄の文字列を、[`ConfigDraft::apply`] へ渡す値にする。文字列のキーで欄が空なら `None`
/// （＝［既定に戻す］）。
///
/// 空文字を `key = ""` として書くと、一覧では値の列が空に見えるだけで未設定と見分けが付かない。
/// 解釈側が空をどう読むかはキーごとに違う（`dropbox.client_id` は #2819 まで空のまま使って壊れた）ので、
/// 書き込み側で未設定へ倒しておけば、そうしたキーが増えても安全に保てる。
/// 未設定の文字列のキーは空の欄で開くので、打って消しただけでもここへ来る。
pub fn parse_edit(spec: &ConfigKeySpec, text: &str) -> Result<Option<toml::Value>, Reject> {
    if spec.kind == KeyKind::Str && text.is_empty() {
        return Ok(None);
    }
    parse_input(spec, text).map(Some)
}

/// 入力した値の正規の文字列（`ConfigKeySpec::effective` と突き合わせる形）。
fn canonical(value: &toml::Value) -> Option<String> {
    match value {
        toml::Value::Boolean(b) => Some(b.to_string()),
        toml::Value::Integer(i) => Some(i.to_string()),
        toml::Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// 値の表示。文字列は引用符なしの素の文字列、表の配列は件数、ほかは TOML のインライン表記。
fn format_value(spec: &ConfigKeySpec, value: &toml::Value) -> String {
    match (spec.kind, value) {
        (KeyKind::TableArray, toml::Value::Array(items)) => {
            crate::fl!(
                "settings-config-list-count",
                count = items.len().to_string()
            )
        }
        (_, toml::Value::String(s)) => s.clone(),
        (_, other) => other.to_string(),
    }
}

/// 未設定のときの表示。既定値が分かるキーはそれを添える。
pub fn default_display(spec: &ConfigKeySpec) -> String {
    match spec.effective.map(|f| f(&AppConfig::default())) {
        Some(value) if !value.is_empty() => {
            crate::fl!("settings-config-list-default", value = value)
        }
        _ => crate::fl!("settings-config-list-unset"),
    }
}

/// ヒント欄の文面。種類・範囲・候補・既定値と、読み取り専用ならその理由。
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

/// 編集中の設定。`base` は開いた時点の config。
pub struct ConfigDraft {
    base: AppConfig,
    /// `base` を TOML の値へ写したもの（表示と「変えていないか」の比較に使う）。
    base_value: toml::Value,
    /// 編集したキーと値。`None` は「未設定に戻す」。
    dirty: BTreeMap<&'static str, Option<toml::Value>>,
}

impl ConfigDraft {
    pub fn new(base: AppConfig) -> Self {
        let base_value = key_value::to_value(&base).unwrap_or_else(|e| {
            log::warn!("設定一覧: 設定を TOML へ写せませんでした: {e}");
            toml::Value::Table(toml::map::Map::new())
        });
        Self {
            base,
            base_value,
            dirty: BTreeMap::new(),
        }
    }

    /// キーの部分一致（大文字小文字を無視）で絞った行。並びは [`CATALOG`] のまま。
    pub fn rows(&self, filter: &str) -> Vec<&'static ConfigKeySpec> {
        let needle = filter.trim().to_lowercase();
        CATALOG
            .iter()
            .filter(|spec| needle.is_empty() || spec.key.to_lowercase().contains(&needle))
            .collect()
    }

    /// いま設定されている値（編集中ならその値）。未設定は `None`。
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

    /// `base` に編集を全部当てた設定。
    fn working(&self) -> AppConfig {
        let mut config = self.base.clone();
        self.write_into(&mut config);
        config
    }

    fn write_into(&self, config: &mut AppConfig) {
        for (key, value) in &self.dirty {
            match key_value::set(config, key, value.clone()) {
                Ok(updated) => *config = updated,
                Err(e) => log::warn!("設定一覧: '{key}' を書けませんでした: {e}"),
            }
        }
    }

    /// `key` を `value` に（`None` は未設定に）する。検証に通らなければ何も変えない。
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

        // 受け付けても、解釈の側が値を黙って既定へ落とすことがある（1 文字でない区切りなど）。
        // 画面には入れた値が残って効かない形になるので、実効値が入力と違えば弾く。
        if let (Some(effective), Some(wanted)) =
            (spec.effective, value.as_ref().and_then(canonical))
            && effective(&updated) != wanted
        {
            return Err(Reject::FallsBackToDefault);
        }

        // 未設定のキーへ既定と同じ値を入れても、明示の値にはしない。書くと、既定が将来変わっても
        // そのキーだけ追従しなくなる。コンボは未設定のとき既定を選んだ状態で開くので、何も
        // 変えずに［適用］しただけでこれが起きる。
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

    /// 編集したキーだけを `config` へ書く。編集が無ければ何もしない。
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
        config_catalog::find(key).unwrap_or_else(|| panic!("'{key}' がカタログに無い"))
    }

    fn int(n: i64) -> Option<toml::Value> {
        Some(toml::Value::Integer(n))
    }

    /// 文字列のキーの欄を空にして適用すると、`key = ""` でなく未設定に戻る。`dropbox.client_id` の
    /// 解釈側は #2819 で空を未設定と同じに読む（#2821 以降は未構成）が、書き込み側は解釈側に頼らず未設定へ倒す。
    #[test]
    fn an_empty_string_input_resets_instead_of_writing_empty() {
        const KEY: &str = "dropbox.client_id";
        assert_eq!(parse_edit(spec(KEY), ""), Ok(None));
        assert_eq!(
            parse_edit(spec(KEY), "id"),
            Ok(Some(toml::Value::String("id".into())))
        );
        // 文字列以外の空欄は従来どおり型の検査で弾く。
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

    /// 未設定のキーへ既定と同じ値を適用しても、明示の値として書かない（既定が変わったとき
    /// 追従しなくなる）。コンボは未設定のとき既定を選んで開くので、そのまま［適用］すると起きる。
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

    #[test]
    fn the_filter_matches_keys() {
        let draft = ConfigDraft::new(AppConfig::default());

        let network = draft.rows("network");
        assert!(!network.is_empty());
        assert!(network.iter().all(|s| s.key.contains("network")));
        assert!(network.iter().any(|s| s.key == TIMEOUT));

        assert_eq!(draft.rows("").len(), CATALOG.len(), "空は全件");
        assert_eq!(draft.rows("  ").len(), CATALOG.len(), "空白だけも全件");
        assert_eq!(draft.rows("NETWORK").len(), network.len(), "大小を無視する");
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
        draft.apply(TIMEOUT, int(1500)).expect("範囲内の整数");

        let mut config = base.clone();
        draft.write(&mut config);

        let mut before = to_value(&base).unwrap();
        let mut after = to_value(&config).unwrap();
        assert_eq!(get(&after, TIMEOUT), Some(&toml::Value::Integer(1500)));
        for value in [&mut before, &mut after] {
            value.as_table_mut().unwrap().remove("network");
        }
        assert_eq!(after, before, "ほかのキーは変わらない");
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
        // 入力の検査を通っても、設定へ戻せない値は apply が弾く。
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
            .expect("専用パネルのあるキー");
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

        draft.apply(TIMEOUT, None).expect("取り除ける");
        assert_eq!(draft.state(spec(TIMEOUT)), State::Edited);

        let mut config = base;
        draft.write(&mut config);
        assert_eq!(get(&to_value(&config).unwrap(), TIMEOUT), None);
    }

    #[test]
    fn a_value_that_falls_back_to_the_default_is_rejected() {
        let mut draft = ConfigDraft::new(AppConfig::default());
        let key = "file_operations.flatten_separator";

        // 区切りは 1 文字だけ。2 文字は解釈の側が黙って既定へ落とす。
        assert_eq!(
            draft.apply(key, Some(toml::Value::String("ab".into()))),
            Err(Reject::FallsBackToDefault)
        );
        assert_eq!(
            draft.state(spec(key)),
            State::Default,
            "弾いたら何も残さない"
        );
        // 1 文字は通る。
        draft
            .apply(key, Some(toml::Value::String("+".into())))
            .expect("1 文字は受け付ける");

        // 実効値の無いキー（既定へ落ちるかを測れない）は通る。
        draft
            .apply(
                "theme.alternating_row_light",
                Some(toml::Value::String("#ffffff".into())),
            )
            .expect("実効値の無い文字列");
    }

    #[test]
    fn setting_back_to_the_base_value_drops_the_edit() {
        let mut draft = ConfigDraft::new(AppConfig::default());
        draft.apply(TIMEOUT, int(1500)).unwrap();
        assert_eq!(draft.state(spec(TIMEOUT)), State::Edited);

        // 未設定に戻すと、開いた時点（未設定）と同じ＝編集ではなくなる。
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
            "文字列は引用符なし"
        );

        let literal = parse_input(spec("preview.excludes"), r#"["a", "b"]"#).unwrap();
        assert_eq!(
            format_value(spec("preview.excludes"), &literal),
            r#"["a", "b"]"#
        );
        assert!(parse_input(spec("preview.excludes"), "[").is_err());
        assert!(
            parse_input(spec("preview.excludes"), "1\nw = 2").is_err(),
            "値の外へキーを足せない"
        );
    }
}
