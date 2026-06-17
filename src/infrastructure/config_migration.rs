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
/// `from`/`to` は 0 から `CURRENT_CONFIG_VERSION` まで 1 ずつ連続していなければ
/// ならない（`test_migrations_chain_is_contiguous` で保証）。`migrate` はこの
/// チェーンを順にたどって現在のバージョンを 1 段ずつ進めるため、途中の段を
/// 省略するとそれ以降の migration がスキップされてしまう。
///
/// 新しい破壊的スキーマ変更を入れるときは、`CURRENT_CONFIG_VERSION` を
/// インクリメントした上で、ここへ連続する `Migration` を追加する。
///
/// 現行スキーマ（v1）は version 導入前のスキーマ（v0）と構造的に互換なため、
/// v0→v1 は実質的な変換が不要だが、チェーンを途切れさせないよう no-op の
/// エントリとして明示しておく（省略すると将来 v2 を追加したとき、versionless な
/// 既存 v0 設定が v1→v2 をスキップしてしまう）。
pub const MIGRATIONS: &[Migration] = &[Migration {
    from: 0,
    to: 1,
    apply: |_value| {},
}];

/// `from` バージョンの生の TOML 値を現行スキーマへ変換する。
///
/// `MIGRATIONS` を順にたどり、現在のバージョンと `from` が一致するステップを
/// 適用してバージョンを 1 段ずつ進める。最後にトップレベルの `version`
/// フィールドを実際に到達したバージョンへ更新する。戻り値は到達したバージョン
/// （チェーンが連続している限り `CURRENT_CONFIG_VERSION`）。
///
/// `from` が `CURRENT_CONFIG_VERSION` より大きい（未来のバージョンで保存された）
/// 場合は何も変換せず、`version` も書き換えない。新しいフィールドは
/// `Option`/`#[serde(default)]` で吸収される前提で、そのままデシリアライズを試みる。
pub fn migrate(value: &mut toml::Value, from: u32) -> u32 {
    if from >= CURRENT_CONFIG_VERSION {
        return from;
    }

    let mut current = from;
    // チェーンを順にたどり、現在のバージョンと from が一致するステップを適用して
    // 1 段ずつ進める。MIGRATIONS は 0..CURRENT_CONFIG_VERSION まで連続している前提。
    for migration in MIGRATIONS {
        if migration.from == current {
            (migration.apply)(value);
            current = migration.to;
        }
    }

    // version フィールドを実際に到達したバージョンへ更新する。
    if let Some(table) = value.as_table_mut() {
        table.insert("version".to_string(), toml::Value::Integer(current as i64));
    }

    current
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
    fn test_migrations_chain_is_contiguous() {
        // MIGRATIONS は 0 から CURRENT_CONFIG_VERSION まで from/to が 1 ずつ連続して
        // いなければならない。CURRENT_CONFIG_VERSION を上げたのに対応する migration を
        // 追加し忘れると、versionless な既存設定が以降の migration をスキップしてしまう。
        let mut expected = 0;
        for m in MIGRATIONS {
            assert_eq!(m.from, expected, "migration の from が連続していない");
            assert_eq!(
                m.to,
                expected + 1,
                "migration は 1 バージョンずつ進めること"
            );
            expected = m.to;
        }
        assert_eq!(
            expected, CURRENT_CONFIG_VERSION,
            "MIGRATIONS は CURRENT_CONFIG_VERSION まで到達すること"
        );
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
