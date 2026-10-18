//! アプリが持つデータファイル（`config.toml` / `tags.toml` / `tab_sets.toml` /
//! `folder_sizes.toml` / `operation_log.jsonl`）の置き場所（#1317）。
//!
//! NextFiler はポータブル運用を前提に、設定を **実行ファイルの隣**へ置く（`%APPDATA%` では
//! ない）。導出をファイルごとに書くと、`main` が `config.toml` を読む場所と別のモジュールが
//! `tags.toml` を読む場所が食い違いうる——同じ「アプリのデータ置き場」を指すものは、ここ 1 か所
//! から派生させる。
//!
//! 実行ファイルのパスが取れない環境ではカレントディレクトリへ落とす。これは
//! `ConfigRepository` が以前から持っていた振る舞いと同じで、起動を妨げないための最後の手段。

use std::path::PathBuf;

/// アプリのデータファイルを置くディレクトリ（実行ファイルのある場所）。
pub fn data_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 設定ファイル（`config.toml`）のパス。
pub fn config_file() -> PathBuf {
    data_dir().join("config.toml")
}

/// タグファイル（`tags.toml`, #1317）のパス。
pub fn tags_file() -> PathBuf {
    data_dir().join("tags.toml")
}

/// タブセットファイル（`tab_sets.toml`, #1396）のパス。
pub fn tab_sets_file() -> PathBuf {
    data_dir().join("tab_sets.toml")
}

/// フォルダーサイズキャッシュファイル（`folder_sizes.toml`, #1415）のパス。
pub fn folder_sizes_file() -> PathBuf {
    data_dir().join("folder_sizes.toml")
}

/// 永続操作ログ（`operation_log.jsonl`, #1449）のパス。
pub fn operation_log_file() -> PathBuf {
    data_dir().join("operation_log.jsonl")
}

/// 仮想ごみ箱（#1434）の退避フォルダー（`virtual-trash`）のパス。
pub fn virtual_trash_dir() -> PathBuf {
    data_dir().join("virtual-trash")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 設定・タグ・タブセット・フォルダーサイズキャッシュは**同じディレクトリ**に置く。
    /// 別々に導出していると、片方だけ相対パスへフォールバックしたときに離れた場所を
    /// 読み書きする。
    #[test]
    fn config_and_tags_live_side_by_side() {
        assert_eq!(config_file().parent(), tags_file().parent());
        assert_eq!(config_file().parent(), tab_sets_file().parent());
        assert_eq!(config_file().parent(), folder_sizes_file().parent());
        assert_eq!(config_file().parent(), operation_log_file().parent());
        assert_eq!(config_file().parent(), Some(data_dir().as_path()));
    }

    #[test]
    fn file_names_are_what_the_docs_say() {
        assert_eq!(config_file().file_name().unwrap(), "config.toml");
        assert_eq!(tags_file().file_name().unwrap(), "tags.toml");
        assert_eq!(tab_sets_file().file_name().unwrap(), "tab_sets.toml");
        assert_eq!(
            folder_sizes_file().file_name().unwrap(),
            "folder_sizes.toml"
        );
        assert_eq!(virtual_trash_dir().file_name().unwrap(), "virtual-trash");
        assert_eq!(virtual_trash_dir().parent(), Some(data_dir().as_path()));
    }
}
