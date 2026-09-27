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
/// v1 は version 導入前のスキーマ（v0）と構造的に互換なため、v0→v1 は実質的な
/// 変換が不要だが、チェーンを途切れさせないよう no-op のエントリとして明示して
/// おく（省略すると v1→v2 以降を versionless な既存 v0 設定がスキップしてしまう）。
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

/// v1→v2: 空ユーザーの SFTP 正規 URL から `@` を落とす（#1232）。
///
/// `VirtualPath::Sftp` の `to_canonical_url()` は user が空でも `sftp://@host:port/path`
/// と `@` を出していたが、FTP / WebDAV および同バリアントの `address_bar_path` に
/// 揃えて `sftp://host:port/path` を出すようになった。正規 URL を**文字列キーとして
/// 等値比較する**永続データは、旧表記のままだと実行時に生成される新表記と一致せず
/// 孤立するため、ここで書き換える。
///
/// 対象は次の 3 つ。
///
/// - `folder_views` のキー（`AppConfig::folder_view` は完全一致を優先し、無ければ大小を畳んで
///   照合する。#2302。ここで書き換えるのは、sftp は畳まない対象なので旧表記のままだと
///   実行時に生成される新表記と一致せず孤立するため）
/// - `registered_folders[].path`（登録フォルダーのトグル／解除が `path` の等値比較）
/// - `history.input_history` / `history.history`（いずれも `to_canonical_url()` の文字列を
///   そのまま並べたもの）。とくに `input_history` は `HistoryManager::add_history` が
///   保存文字列を `==` で重複排除するため、旧表記が残ると同じ場所へ移動したときに
///   新表記が別項目として積まれ、アドレスバー履歴に見た目が同じ項目が二重に残る。
///   変換で同一になった項目はここで畳む（先頭＝新しいほうを残す）。`history` は
///   `current_index` が指す位置を壊さないよう、要素数を変えず表記だけ揃える。
///
/// `pinned_folders` は対象外。`PinnedFolderManager::load_state` が読み込み時に
/// `from_string().to_canonical_url()` で正規化するため、旧表記のまま読んでも新表記へ
/// 揃い、次回保存で書き戻される。ペインパス・タブは `from_string` で解決するだけで
/// 等値比較のキーにしないため、こちらも変換不要。
///
/// 新表記のエントリが既に在る場合（手編集でしか起こらない）は書き換えずに残す。
/// 明示的に書かれたほうを優先し、どちらの設定も失わないため。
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

    // アドレスバーの入力履歴（新しい順）。変換後に同一となった項目は先頭だけ残す。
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

    // 戻る／進むの履歴。`current_index` が位置を指すので要素は落とさない。
    if let Some(array) = history_array(value, "history") {
        for entry in array.iter_mut() {
            let Some(new) = entry.as_str().and_then(strip_empty_sftp_user) else {
                continue;
            };
            *entry = toml::Value::String(new);
        }
    }
}

/// `[history]` テーブル配下の文字列配列を取り出す。欠如していれば `None`。
fn history_array<'a>(value: &'a mut toml::Value, key: &str) -> Option<&'a mut Vec<toml::Value>> {
    value
        .get_mut("history")
        .and_then(|history| history.get_mut(key))
        .and_then(|entries| entries.as_array_mut())
}

/// `sftp://@host:port/path`（空ユーザーの旧正規 URL）から `@` を落とす。
/// 対象でなければ `None`。`sftp://user@host:…` は接頭辞が一致しないため素通りする。
fn strip_empty_sftp_user(url: &str) -> Option<String> {
    url.strip_prefix("sftp://@")
        .map(|rest| format!("sftp://{}", rest))
}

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

    /// `folder_views` のキー（`AppConfig::folder_view` が生キーで引く）から
    /// 空ユーザーの `@` が落ち、値（ビュー設定）はそのまま移ること。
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
            "旧キーが残っている"
        );
        let entry = views
            .get("sftp://example.com:22/home")
            .expect("新キーへ移っていない");
        assert_eq!(entry["sort_role"].as_str(), Some("size"));
        assert_eq!(entry["sort_descending"].as_bool(), Some(true));
    }

    /// ユーザー名付きの SFTP と他スキームは書き換え対象外。`sftp://@` の接頭辞に
    /// 一致するものだけを触ることを固定する。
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

    /// 登録フォルダーは `path` の等値比較でトグル／解除するため、`path` も
    /// 書き換える。ラベルなど同エントリの他フィールドは保持する。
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
        // ユーザー名付きは素通り。
        assert_eq!(
            folders[1]["path"].as_str(),
            Some("sftp://bob@example.com:22/srv")
        );
    }

    /// 新表記が既に在る（手編集でしか起こらない）場合は書き換えず、双方を残す。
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
            "旧キーを捨てている"
        );
        assert_eq!(
            views["sftp://example.com:22/home"]["sort_role"].as_str(),
            Some("name"),
            "既存の新キーを上書きしている"
        );
    }

    /// アドレスバーの入力履歴も書き換える。`HistoryManager::add_history` は保存文字列を
    /// `==` で重複排除するため、旧表記が残ると同じ場所へ移動したときに新表記が別項目
    /// として積まれ、見た目が同じ項目が二重に残る。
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

    /// 変換の結果として重複した入力履歴は、先頭（新しいほう）だけ残して畳む。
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

    /// 戻る／進むの履歴は `current_index` が位置を指すため、表記だけ揃えて
    /// 要素は落とさない（畳むと index が別の場所を指す）。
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

    /// versionless（v0）の設定も v0→v1→v2 とチェーンをたどり、v1→v2 の変換が
    /// 適用されること（段を飛ばすと旧キーが残る）。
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
        // 未来のバージョンで保存されたファイルは変換せずそのまま残す。
        let future = CURRENT_CONFIG_VERSION + 5;
        let mut value: toml::Value =
            toml::from_str(&format!("version = {future}\n[window]\nwidth = 800")).unwrap();
        let reached = migrate(&mut value, future);
        assert_eq!(reached, future);
        assert_eq!(read_version(&value), future);
    }
}
