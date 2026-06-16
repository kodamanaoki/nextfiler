//! 設定ファイルのバージョン間 migration。
//!
//! 設定スキーマを破壊的に変更（キー名変更・型変更・フィールド廃止など）すると、
//! ユーザーが既に持っている古い設定ファイルがそのままでは読めなくなる。
//! これを防ぐため、設定ファイルにバージョン番号を持たせ、読み込み時に
//! 古いバージョンの生の TOML 値を現行スキーマの形へ段階的に変換してから
//! [`AppConfig`](crate::domain::config::AppConfig) へデシリアライズする。
//!
//! ```text
//! config(v0) ──[migrate v0→v1]──[migrate v1→v2]──► AppConfig(現行)
//! ```
//!
//! 各 [`Migration`] は生の [`toml::Value`] を直接書き換える。これにより
//! キー名変更や廃止フィールドの統合といった、型付き構造体では表現しづらい
//! 変換も柔軟に記述できる（Dolphin の `.upd` スクリプトに相当）。

use crate::domain::config::CURRENT_CONFIG_VERSION;

/// 設定スキーマの 1 バージョン分の変換ステップ。
pub struct Migration {
    /// 変換元バージョン。
    pub from: u32,
    /// 変換先バージョン。
    pub to: u32,
    /// 生の TOML 値を `from` のスキーマから `to` のスキーマへ変換する。
    pub apply: fn(&mut toml::Value),
}

/// バージョン昇順に並んだ migration のチェーン。
///
/// 新しい破壊的スキーマ変更を入れるときは、`CURRENT_CONFIG_VERSION` を
/// インクリメントした上で、ここへ `from`/`to` が連続する `Migration` を追加する。
///
/// 現行スキーマ（v1）は version 導入前のスキーマ（v0）と構造的に互換なため、
/// v0→v1 は version フィールドの付与のみで実質的な変換は不要（ノーオペ）。
/// このノーオペ migration は省略しており、`migrate` がバージョン番号だけを
/// `CURRENT_CONFIG_VERSION` へ引き上げる。
pub const MIGRATIONS: &[Migration] = &[];

/// `from` バージョンの生の TOML 値を現行スキーマへ変換する。
///
/// `MIGRATIONS` のうち `from` 以降に該当するステップを順に適用し、
/// 最後にトップレベルの `version` フィールドを `CURRENT_CONFIG_VERSION` へ更新する。
/// 戻り値は到達したバージョン（常に `CURRENT_CONFIG_VERSION`）。
///
/// `from` が `CURRENT_CONFIG_VERSION` より大きい（未来のバージョンで保存された）
/// 場合は何も変換せず、`version` も書き換えない。新しいフィールドは
/// `Option`/`#[serde(default)]` で吸収される前提で、そのままデシリアライズを試みる。
pub fn migrate(value: &mut toml::Value, from: u32) -> u32 {
    if from >= CURRENT_CONFIG_VERSION {
        return from;
    }

    let mut current = from;
    // チェーンを from から順にたどる。各ステップの from が現在のバージョンと
    // 一致するものだけを適用する（MIGRATIONS はバージョン連続を前提とする）。
    for migration in MIGRATIONS {
        if migration.from == current {
            (migration.apply)(value);
            current = migration.to;
        }
    }

    // version フィールドを現行へ更新する（v0→v1 のノーオペ分を含む）。
    if let Some(table) = value.as_table_mut() {
        table.insert(
            "version".to_string(),
            toml::Value::Integer(CURRENT_CONFIG_VERSION as i64),
        );
    }

    CURRENT_CONFIG_VERSION
}

/// 生の TOML 値からトップレベルの `version` を読み取る。欠如・非整数の場合は 0。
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
        // version 欠如（v0）のファイルは現行バージョンへ引き上げられる。
        let mut value: toml::Value = toml::from_str("[window]\nwidth = 800").unwrap();
        let reached = migrate(&mut value, 0);
        assert_eq!(reached, CURRENT_CONFIG_VERSION);
        assert_eq!(read_version(&value), CURRENT_CONFIG_VERSION);
    }

    #[test]
    fn test_migrate_already_current_is_noop() {
        let mut value: toml::Value = toml::from_str("version = 1\n[window]\nwidth = 800").unwrap();
        let reached = migrate(&mut value, CURRENT_CONFIG_VERSION);
        assert_eq!(reached, CURRENT_CONFIG_VERSION);
        assert_eq!(read_version(&value), CURRENT_CONFIG_VERSION);
    }

    #[test]
    fn test_migrate_future_version_left_untouched() {
        // 未来のバージョンで保存されたファイルは変換せずそのまま残す。
        let future = CURRENT_CONFIG_VERSION + 5;
        let mut value: toml::Value =
            toml::from_str(&format!("version = {future}\n[window]\nwidth = 800")).unwrap();
        let reached = migrate(&mut value, future);
        assert_eq!(reached, future);
        assert_eq!(read_version(&value), future);
    }
}
