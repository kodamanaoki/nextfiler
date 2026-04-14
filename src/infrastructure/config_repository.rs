use crate::domain::config::{AppConfig, ConfigStore};
use std::fs;
use std::path::PathBuf;
#[cfg(test)]
use tempfile;

pub struct ConfigRepository {
    file_path: PathBuf,
}

impl ConfigStore for ConfigRepository {
    /// 設定ファイルを読み込む。
    ///
    /// # エラーハンドリング方針
    /// 設定ファイルの読み込みや TOML パースに失敗した場合は、
    /// アプリケーションの起動を妨げないようデフォルト値で続行する。
    /// これは意図的な設計であり、設定ファイルが壊れていても
    /// ユーザーが操作できる状態を維持することを優先する。
    /// 失敗内容は warn ログに記録する。
    fn load(&self) -> AppConfig {
        if self.file_path.exists() {
            match fs::read_to_string(&self.file_path) {
                Ok(content) => match toml::from_str::<AppConfig>(&content) {
                    Ok(config) => {
                        return config;
                    }
                    Err(e) => log::warn!(
                        "Failed to parse config TOML, falling back to defaults: {:?}",
                        e
                    ),
                },
                Err(e) => log::warn!(
                    "Failed to read config file, falling back to defaults: {:?}",
                    e
                ),
            }
        }
        // ファイルが存在しない場合もデフォルト値を返す（初回起動時の正常系）
        AppConfig::default()
    }

    fn save(&self, config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
        let content = toml::to_string(config)?;
        fs::write(&self.file_path, content)?;
        Ok(())
    }
}

impl ConfigRepository {
    pub fn new(file_name: &str) -> Self {
        let file_path = PathBuf::from(file_name);
        Self { file_path }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// テスト用の一時設定ファイルと ConfigRepository を作成するヘルパー。
    /// `NamedTempFile` を返すことでスコープ終了時に自動削除される。
    fn setup_temp_config() -> (tempfile::NamedTempFile, ConfigRepository) {
        let temp_file =
            tempfile::NamedTempFile::new().expect("テスト用一時ファイルの作成に失敗しました");
        let file_path = temp_file
            .path()
            .to_str()
            .expect("一時ファイルパスの文字列変換に失敗しました")
            .to_string();
        let repo = ConfigRepository::new(&file_path);
        (temp_file, repo)
    }

    #[test]
    fn test_save_and_load() {
        let (_temp_file, repo) = setup_temp_config();

        // NamedTempFile は空ファイルを作成するため、存在するが空の状態
        // 空ファイルは TOML パース失敗 → デフォルト値を返す
        let default_config = repo.load();
        assert_eq!(default_config.window.width, 1024); // Default

        let mut new_config = default_config.clone();
        new_config.window.width = 1280;
        new_config.window.splitter_pos = Some(0.7);

        repo.save(&new_config)
            .expect("設定の保存に失敗しました");

        let loaded_config = repo.load();
        assert_eq!(loaded_config.window.width, 1280);
        assert_eq!(loaded_config.window.splitter_pos, Some(0.7));
    }

    #[test]
    fn test_load_nonexistent_file_returns_default() {
        let temp_dir =
            tempfile::tempdir().expect("テスト用一時ディレクトリの作成に失敗しました");
        let file_path = temp_dir.path().join("nonexistent_config.toml");
        let repo = ConfigRepository::new(
            file_path
                .to_str()
                .expect("一時ファイルパスの文字列変換に失敗しました"),
        );

        // ファイルが存在しない場合はデフォルト値で続行する（初回起動時の正常系）
        let config = repo.load();
        assert_eq!(config.window.width, 1024);
    }

    #[test]
    fn test_load_invalid_toml_returns_default() {
        let (_temp_file, repo) = setup_temp_config();
        fs::write(_temp_file.path(), "invalid_toml_content = [")
            .expect("テスト用 TOML 書き込みに失敗しました");

        // TOML パース失敗時はデフォルト値で続行する（warn ログが記録される）
        let config = repo.load();
        assert_eq!(config.window.width, 1024);
    }
}
