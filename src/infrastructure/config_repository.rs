use crate::domain::config::{AppConfig, CURRENT_CONFIG_VERSION, ConfigStore};
use crate::infrastructure::config_migration::{migrate, read_version};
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
    ///
    /// # migration
    /// 設定ファイルはまず生の TOML 値として読み込み、トップレベルの `version`
    /// を確認した上で `migrate` により現行スキーマ（`CURRENT_CONFIG_VERSION`）へ
    /// 段階的に変換してから `AppConfig` へデシリアライズする。
    /// version フィールドが無い古いファイルは v0 とみなされる。
    fn load(&self) -> AppConfig {
        if self.file_path.exists() {
            match fs::read_to_string(&self.file_path) {
                Ok(content) => match toml::from_str::<toml::Value>(&content) {
                    Ok(mut value) => {
                        let from = read_version(&value);
                        migrate(&mut value, from);
                        match value.try_into::<AppConfig>() {
                            Ok(config) => return config,
                            Err(e) => log::warn!(
                                "Failed to deserialize migrated config, falling back to defaults: {:?}",
                                e
                            ),
                        }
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
        // 保存時は常に現行バージョンを書き込む。
        let mut config = config.clone();
        config.version = CURRENT_CONFIG_VERSION;
        let content = toml::to_string(&config)?;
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

        repo.save(&new_config).expect("設定の保存に失敗しました");

        let loaded_config = repo.load();
        assert_eq!(loaded_config.window.width, 1280);
        assert_eq!(loaded_config.window.splitter_pos, Some(0.7));
    }

    #[test]
    fn test_load_nonexistent_file_returns_default() {
        let temp_dir = tempfile::tempdir().expect("テスト用一時ディレクトリの作成に失敗しました");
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

    /// version フィールド導入前（v0）の固定設定ファイルが、新コードでも
    /// 設定値を保持したまま読み込めることを保証する migration の回帰テスト。
    ///
    /// このサンプル文字列は将来も変更しないこと。スキーマを破壊的に変更した際に
    /// 旧ファイルが読めなくなる退行を検出する役目を持つ。
    #[test]
    fn test_load_v0_config_without_version_field() {
        let (_temp_file, repo) = setup_temp_config();
        // version フィールドを持たない v0 形式の設定ファイル。
        let v0_toml = "\
language = \"ja\"

[window]
x = 200
y = 150
width = 1440
height = 900
is_maximized = true
is_dual_pane = true
show_tree_view = false
splitter_pos = 0.6

[theme]
mode = \"dark\"
font_size = 14
";
        fs::write(_temp_file.path(), v0_toml).expect("テスト用 TOML 書き込みに失敗しました");

        let config = repo.load();
        // 旧ファイルの設定値が失われていないこと。
        assert_eq!(config.window.width, 1440);
        assert_eq!(config.window.height, 900);
        assert!(config.window.is_maximized);
        assert!(config.window.is_dual_pane);
        assert!(!config.window.show_tree_view);
        assert_eq!(config.window.splitter_pos, Some(0.6));
        assert_eq!(config.language, Some("ja".to_string()));
        let theme = config.theme.expect("theme should be present");
        assert_eq!(theme.mode, "dark");
        assert_eq!(theme.font_size, Some(14));
        // migration により現行バージョンへ引き上げられていること。
        assert_eq!(
            config.version,
            crate::domain::config::CURRENT_CONFIG_VERSION
        );
    }

    /// save 時に常に現行バージョンが書き込まれ、再 load で往復できることを確認する。
    #[test]
    fn test_save_writes_current_version() {
        let (_temp_file, repo) = setup_temp_config();
        // version=0 のまま渡しても保存時に現行バージョンへ更新される。
        let config = AppConfig::default();
        assert_eq!(config.version, 0);
        repo.save(&config).expect("設定の保存に失敗しました");

        let content = fs::read_to_string(_temp_file.path()).expect("読み込み失敗");
        assert!(
            content.contains(&format!(
                "version = {}",
                crate::domain::config::CURRENT_CONFIG_VERSION
            )),
            "保存内容に現行バージョンが含まれること: {content}"
        );

        let loaded = repo.load();
        assert_eq!(
            loaded.version,
            crate::domain::config::CURRENT_CONFIG_VERSION
        );
    }
}
