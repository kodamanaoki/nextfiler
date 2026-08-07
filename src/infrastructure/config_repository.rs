use crate::domain::config::{AppConfig, CURRENT_CONFIG_VERSION, ConfigLoadFailure, ConfigStore};
use crate::infrastructure::config_migration::{migrate, read_version};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use tempfile;

pub struct ConfigRepository {
    file_path: PathBuf,
    /// 読めなかった原本を退避できていない（#1290）。真のあいだ [`ConfigStore::save`] は
    /// 書き込みを拒否する。
    ///
    /// 退避が失敗しても save を許すと、既定へ落ちた `AppConfig` の保存が**唯一残っている
    /// 原本を上書きして消す**。保存を止めるほうは設定が 1 回分保存されないだけで、
    /// 書いた設定は手元に残る。
    save_blocked: AtomicBool,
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
    ///
    /// # 失敗の通知
    /// 既定へ落ちた事実を知る必要がある起動時の 1 回だけは
    /// [`ConfigRepository::load_reporting`] を使う（#1290）。ここは従来どおり失敗を捨てる
    /// ——読み直しは選択が動くたびにも走るため、都度通知する類のものではない。
    fn load(&self) -> AppConfig {
        self.load_reporting().0
    }

    /// 設定ファイルへ書き込む。
    ///
    /// 読めなかった原本を退避できていないあいだ（`save_blocked`）は書き込みを拒否する。
    /// この状態で書くと、既定へ落ちた `AppConfig` が唯一残っている原本を上書きして消すため
    /// （#1290）。
    fn save(&self, config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
        if self.save_blocked.load(Ordering::Relaxed) {
            return Err(format!(
                "refusing to overwrite {} with defaults: the unreadable original could not be preserved",
                self.file_path.display()
            )
            .into());
        }
        // 保存時は常に現行バージョンを書き込む。
        let mut config = config.clone();
        config.version = CURRENT_CONFIG_VERSION;
        let content = serialize_config(&config)?;
        fs::write(&self.file_path, content)?;
        Ok(())
    }
}

/// `AppConfig` を TOML 文字列へシリアライズする。
///
/// `toml::to_string` は `Vec<RegisteredFolder>` をテーブル配列
/// （`[[registered_folders]]`）として 1 エントリ 1 ブロックで書き出すため、
/// エントリ数が増えると設定ファイルが冗長になる。そこで保存時のみ
/// `toml_edit` で `registered_folders` をインラインテーブルの配列へ整形し、
/// まとめて記載する。他のセクション（`[window]` など）の書式は変更しない。
///
/// 読み込み側は serde のデシリアライズで両書式を区別なく扱えるため、
/// 既存のテーブル配列形式の設定ファイルもそのまま読み込める。
fn serialize_config(config: &AppConfig) -> Result<String, Box<dyn std::error::Error>> {
    let base = toml::to_string(config)?;
    let mut doc: toml_edit::DocumentMut = base.parse()?;

    let inline = doc
        .get("registered_folders")
        .and_then(|item| item.as_array_of_tables())
        .map(|aot| {
            let mut arr = toml_edit::Array::new();
            for table in aot {
                let mut it = toml_edit::InlineTable::new();
                for (key, value) in table.iter() {
                    if let Ok(v) = value.clone().into_value() {
                        it.insert(key, v);
                    }
                }
                // 閉じ波括弧の前に空白を入れて `{ ... }` に整形する。
                it.set_trailing(" ");
                arr.push(it);
            }
            // エントリごとに改行＋インデントして複数行で整形する。
            for elem in arr.iter_mut() {
                elem.decor_mut().set_prefix("\n    ");
            }
            if !arr.is_empty() {
                arr.set_trailing_comma(true);
                arr.set_trailing("\n");
            }
            arr
        });

    if let Some(arr) = inline {
        doc["registered_folders"] = toml_edit::value(arr);
        // キー名と `=` の間に空白を入れる（`registered_folders = [`）。
        if let Some(mut key) = doc.key_mut("registered_folders") {
            key.leaf_decor_mut().set_suffix(" ");
        }
    }

    Ok(doc.to_string())
}

impl ConfigRepository {
    /// 設定ファイルのパスを指定してリポジトリを作る。
    ///
    /// `&str` ではなくパスを受けるのは、**非 UTF-8 のパスでも取りこぼさない**ため。
    /// `to_str()` を通す設計だと、exe のパスが UTF-8 でない環境で呼び出し側が相対名へ
    /// フォールバックし、読む対象そのものが別ファイル（CWD の `config.toml`）に化ける。
    pub fn new(file_path: impl AsRef<Path>) -> Self {
        Self {
            file_path: file_path.as_ref().to_path_buf(),
            save_blocked: AtomicBool::new(false),
        }
    }

    /// 設定を読み込み、**設定全体が既定へ落ちたか**も併せて返す（#1290）。
    ///
    /// 手順は [`ConfigStore::load`] と同一で、違いは失敗を呼び出し側へ渡すことだけ
    /// （`load` はこの関数へ委譲している）。失敗の詳細は従来どおりここで warn ログに残す。
    ///
    /// 失敗でないのは**ファイルが無いときだけ**（初回起動の正常系）。判定に
    /// `Path::exists()` は使わない——metadata の取得失敗も `false` へ潰すため、ACL や
    /// 一時的な I/O エラーで読めないだけの既存ファイルが「無い」に化け、通知も退避も
    /// されないまま既定で上書きされる。`ErrorKind::NotFound` だけを欠損として扱う。
    pub fn load_reporting(&self) -> (AppConfig, Option<ConfigLoadFailure>) {
        let content = match fs::read_to_string(&self.file_path) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // ファイルが無い場合はデフォルト値を返す（初回起動時の正常系）
                return (AppConfig::default(), None);
            }
            Err(e) => {
                log::warn!(
                    "Failed to read config file, falling back to defaults: {:?}",
                    e
                );
                return (AppConfig::default(), Some(ConfigLoadFailure::Read));
            }
        };

        let mut value = match toml::from_str::<toml::Value>(&content) {
            Ok(value) => value,
            Err(e) => {
                log::warn!(
                    "Failed to parse config TOML, falling back to defaults: {:?}",
                    e
                );
                return (AppConfig::default(), Some(ConfigLoadFailure::Parse));
            }
        };

        let from = read_version(&value);
        migrate(&mut value, from);
        match value.try_into::<AppConfig>() {
            Ok(config) => (config, None),
            Err(e) => {
                log::warn!(
                    "Failed to deserialize migrated config, falling back to defaults: {:?}",
                    e
                );
                (AppConfig::default(), Some(ConfigLoadFailure::Deserialize))
            }
        }
    }

    /// 読めなかった設定ファイルを `<元の名前>.invalid` へ退避し、その保存先を返す（#1290）。
    ///
    /// 既定へ落ちた `AppConfig` は**この起動の途中でそのまま保存される**——`main` が
    /// `zip_filename_encoding` の初期化などで早々に `save` を呼ぶため、利用者が通知を見た
    /// ときには原本がファイルからも消えている。通知だけでは書いた設定を取り戻せないので、
    /// **最初の `save` より前**にここを通すこと。
    ///
    /// `rename` ではなく `copy` なのは、退避に失敗しても原本をその場に残すため。
    /// 退避先が既にある場合は上書きする——同じ壊れ方を繰り返したときは新しいほうが
    /// 現状に近い。
    ///
    /// **退避できなかったときは以降の [`ConfigStore::save`] を止める**。原本を残しても
    /// 直後の保存が上書きしてしまえば同じことで、「残す」という契約が守れないため
    /// （退避先が読み取り専用・ディレクトリだった、といったケース）。
    ///
    /// 引数は [`load_reporting`](Self::load_reporting) が返した失敗で、`None`（読めた／
    /// ファイルが無い）なら何もしない。判定を呼び出し側に置くと、正常な設定ファイルまで
    /// 起動のたびに複製する事故が起きうるため、ここで受け取る。
    pub fn preserve_if_unreadable(&self, failure: Option<ConfigLoadFailure>) -> Option<PathBuf> {
        failure?;
        let backup = self.preserve_unreadable();
        if backup.is_none() {
            // 保存を許すと、既定へ落ちた AppConfig が唯一残っている原本を消す。
            self.save_blocked.store(true, Ordering::Relaxed);
            log::error!(
                "Config saving is disabled for this session to keep the unreadable {} intact",
                self.file_path.display()
            );
        }
        backup
    }

    fn preserve_unreadable(&self) -> Option<PathBuf> {
        let mut name = self.file_path.clone().into_os_string();
        name.push(".invalid");
        let backup = PathBuf::from(name);
        match fs::copy(&self.file_path, &backup) {
            Ok(_) => {
                log::warn!(
                    "Preserved unreadable config as {} before it gets overwritten by defaults",
                    backup.display()
                );
                Some(backup)
            }
            Err(e) => {
                log::warn!(
                    "Failed to preserve unreadable config to {}: {:?}",
                    backup.display(),
                    e
                );
                None
            }
        }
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

    /// v1 の固定設定ファイルが、空ユーザー SFTP の正規 URL を新表記（`@` なし）へ
    /// 移されたうえで読み込めることを保証する migration の回帰テスト（#1232）。
    ///
    /// このサンプル文字列は将来も変更しないこと。スキーマを破壊的に変更した際に
    /// 旧ファイルが読めなくなる退行を検出する役目を持つ。
    #[test]
    fn test_load_v1_config_with_empty_user_sftp_keys() {
        let (_temp_file, repo) = setup_temp_config();
        // v1 形式（空ユーザー SFTP が `sftp://@host:port/path`）の設定ファイル。
        let v1_toml = "\
version = 1
registered_folders = [
    { path = \"sftp://@example.com:22/srv\", label = \"配布\" },
]

[window]
x = 100
y = 100
width = 1280
height = 800
is_maximized = false
is_dual_pane = true
show_tree_view = true

[history]
current_index = 0
history = [\"sftp://@example.com:22/home\"]
input_history = [\"sftp://@example.com:22/home\", \"file:///C:/work\"]

[folder_views.\"sftp://@example.com:22/home\"]
sort_role = \"size\"
sort_descending = true
";
        fs::write(_temp_file.path(), v1_toml).expect("テスト用 TOML 書き込みに失敗しました");

        let config = repo.load();
        // フォルダー個別ビュー設定が新表記のキーへ移り、値は保たれていること。
        assert_eq!(
            config.resolved_sort("sftp://example.com:22/home"),
            Some(("size".to_string(), true))
        );
        assert!(
            config.folder_view("sftp://@example.com:22/home").is_none(),
            "旧表記のキーが残っている"
        );
        // 登録フォルダーの path も新表記になり、ラベルは保たれていること。
        let folders = config
            .registered_folders
            .expect("registered_folders should be present");
        assert_eq!(folders[0].path, "sftp://example.com:22/srv");
        assert_eq!(folders[0].label, Some("配布".to_string()));
        // 履歴も新表記へ揃っていること（旧表記が残ると同じ場所が二重に積まれる）。
        let history = config.history.expect("history should be present");
        assert_eq!(history.history, vec!["sftp://example.com:22/home"]);
        assert_eq!(
            history.input_history,
            vec!["sftp://example.com:22/home", "file:///C:/work"]
        );
        // migration により現行バージョンへ引き上げられていること。
        assert_eq!(
            config.version,
            crate::domain::config::CURRENT_CONFIG_VERSION
        );
    }

    /// 部分的にしか書かれていない設定ファイルの 1 ケース。
    struct PartialCase {
        /// 失敗時に出す説明。
        name: &'static str,
        /// `config.toml` の中身（書かれていないセクション・キーは既定になるべき）。
        toml: &'static str,
        /// 読めた `AppConfig` に対する検証。
        check: fn(&AppConfig),
    }

    /// 部分的な `config.toml` が、**書いた値を保ったまま**読めることを確かめる（#1289）。
    ///
    /// 必須フィールド（`Option` でも `#[serde(default)]` でもないフィールド）が 1 つでも
    /// 欠けると `try_into::<AppConfig>()` が失敗し、`load` が設定ファイルを丸ごと捨てて
    /// `AppConfig::default()` を返す。この壊れ方は「デシリアライズが成功すること」を見る
    /// テストでは捕まらない（既定へ落ちた `AppConfig` も型としては正常）ため、
    /// **書いた値が実際に反映されていること**を各ケースでアサートする。
    ///
    /// 併せて「書いていない値が既定になる」ことも確かめる。ここは `WindowConfig::default()`
    /// の値（x=100 / width=1024 …）であって、フィールド**型**の既定（`i32` なら 0）では
    /// ないことを固定する——`#[serde(default)]` をコンテナではなくフィールドに付けると
    /// 幅 0 のウィンドウが復元されるため。
    const PARTIAL_CASES: &[PartialCase] = &[
        PartialCase {
            name: "[[user_commands]] だけ（Issue #1289 の再現手順）",
            toml: "\
[[user_commands]]
name = \"PowerShell\"
program = \"powershell.exe\"
",
            check: |config| {
                let commands = config
                    .user_commands
                    .as_ref()
                    .expect("user_commands が読めていない");
                assert_eq!(commands.len(), 1);
                assert_eq!(commands[0].display_name(), Some("PowerShell"));
                assert_eq!(commands[0].program(), Some("powershell.exe"));
                // 書いていない [window] は既定。型の既定（0）ではない。
                assert_eq!(config.window.width, 1024);
                assert_eq!(config.window.x, 100);
            },
        },
        PartialCase {
            name: "トップレベルの language だけ",
            toml: "language = \"ja\"\n",
            check: |config| {
                assert_eq!(config.language, Some("ja".to_string()));
                assert_eq!(config.window.height, 768);
            },
        },
        PartialCase {
            name: "[theme] に font_size だけ（mode を省く）",
            toml: "\
[theme]
font_size = 14
",
            check: |config| {
                let theme = config.theme.as_ref().expect("theme が読めていない");
                assert_eq!(theme.font_size, Some(14));
                // mode の既定は空文字だが、大事なのは解決結果が
                // [theme] セクションごと無い場合と同じ System になること。
                assert_eq!(
                    crate::presentation::theme::ThemeMode::from(theme.mode.as_str()),
                    crate::presentation::theme::ThemeMode::System
                );
            },
        },
        PartialCase {
            name: "[window] に width だけ",
            toml: "\
[window]
width = 1600
",
            check: |config| {
                assert_eq!(config.window.width, 1600);
                // 残りは WindowConfig::default()。型の既定（0 / false）ではない。
                assert_eq!(config.window.height, 768);
                assert_eq!(config.window.x, 100);
                assert_eq!(config.window.y, 100);
                assert!(config.window.show_tree_view);
                assert!(!config.window.is_maximized);
            },
        },
        PartialCase {
            name: "[history] に history だけ（current_index / input_history を省く）",
            toml: "\
[history]
history = [\"file:///C:/work\"]
",
            check: |config| {
                let history = config.history.as_ref().expect("history が読めていない");
                assert_eq!(history.history, vec!["file:///C:/work"]);
                assert_eq!(history.current_index, 0);
                assert!(history.input_history.is_empty());
            },
        },
        PartialCase {
            name: "registered_folders の 1 件が path を欠く（そのエントリだけ捨てる）",
            toml: "\
language = \"ja\"
registered_folders = [
    { label = \"path のない壊れたエントリ\" },
    { path = 'D:\\Archive', label = \"書庫\" },
]
",
            check: |config| {
                let folders = config
                    .registered_folders
                    .as_ref()
                    .expect("registered_folders が読めていない");
                assert_eq!(folders.len(), 1, "path を欠くエントリだけが捨てられる");
                assert_eq!(folders[0].path, "D:\\Archive");
                assert_eq!(folders[0].label, Some("書庫".to_string()));
                // 壊れたエントリは他の設定を巻き込まない。
                assert_eq!(config.language, Some("ja".to_string()));
            },
        },
        PartialCase {
            name: "[[registered_folders]] テーブル配列で path が空白だけ",
            toml: "\
[[registered_folders]]
path = \"   \"
label = \"空白\"

[[registered_folders]]
path = 'C:\\Projects'
",
            check: |config| {
                let folders = config
                    .registered_folders
                    .as_ref()
                    .expect("registered_folders が読めていない");
                assert_eq!(folders.len(), 1, "空白だけの path は捨てられる");
                assert_eq!(folders[0].path, "C:\\Projects");
            },
        },
    ];

    #[test]
    fn test_partial_config_keeps_written_values() {
        for case in PARTIAL_CASES {
            let (_temp_file, repo) = setup_temp_config();
            fs::write(_temp_file.path(), case.toml).expect("テスト用 TOML 書き込みに失敗しました");

            let config = repo.load();
            (case.check)(&config);

            // ついでに: 部分 config でも migration は現行バージョンまで進む。
            assert_eq!(
                config.version,
                crate::domain::config::CURRENT_CONFIG_VERSION,
                "ケース「{}」",
                case.name
            );
        }
    }

    /// 読み込み結果の 1 ケース（#1290）。
    struct LoadOutcomeCase {
        /// 失敗時に出す説明。
        name: &'static str,
        /// 設定ファイルの中身。`None` はファイルを置かない（初回起動の正常系）。
        toml: Option<&'static str>,
        /// 期待する失敗種別。
        expected: Option<ConfigLoadFailure>,
    }

    /// 「設定全体が既定へ落ちた」ことを `load_reporting` が種別付きで返す（#1290）。
    ///
    /// **ファイルが無い場合を失敗に含めない**のがこの表の要点——初回起動は正常系で、
    /// ここを失敗にすると全ユーザーの初回起動でトーストが出る。
    const LOAD_OUTCOME_CASES: &[LoadOutcomeCase] = &[
        LoadOutcomeCase {
            name: "TOML として壊れている",
            toml: Some("invalid_toml_content = ["),
            expected: Some(ConfigLoadFailure::Parse),
        },
        LoadOutcomeCase {
            name: "キーの型が合わない（width が文字列）",
            toml: Some("[window]\nwidth = \"wide\"\n"),
            expected: Some(ConfigLoadFailure::Deserialize),
        },
        LoadOutcomeCase {
            name: "空ファイル（TOML としては妥当）",
            toml: Some(""),
            expected: None,
        },
        LoadOutcomeCase {
            name: "部分設定（#1289 で許容済み）",
            toml: Some("language = \"ja\"\n"),
            expected: None,
        },
        LoadOutcomeCase {
            name: "ファイルが無い（初回起動の正常系）",
            toml: None,
            expected: None,
        },
    ];

    #[test]
    fn load_reporting_returns_failure_kind() {
        for case in LOAD_OUTCOME_CASES {
            let temp_dir =
                tempfile::tempdir().expect("テスト用一時ディレクトリの作成に失敗しました");
            let file_path = temp_dir.path().join("config.toml");
            if let Some(toml) = case.toml {
                fs::write(&file_path, toml).expect("テスト用 TOML 書き込みに失敗しました");
            }
            let repo = ConfigRepository::new(
                file_path
                    .to_str()
                    .expect("一時ファイルパスの文字列変換に失敗しました"),
            );

            let (config, failure) = repo.load_reporting();
            assert_eq!(failure, case.expected, "ケース「{}」", case.name);
            // 失敗したケースでは既定へ落ちていること（返り値と種別が食い違わない）。
            if case.expected.is_some() {
                assert_eq!(config.window.width, 1024, "ケース「{}」", case.name);
            }
        }
    }

    /// ファイルはあるのに読み取れない場合は `Read` として報告される（#1290）。
    ///
    /// 読み取り不能を作るのに権限をいじると環境依存になるため、設定ファイルの位置に
    /// **ディレクトリ**を置く（`exists()` は真、`read_to_string` は失敗する）。
    #[test]
    fn load_reporting_reports_read_failure() {
        let temp_dir = tempfile::tempdir().expect("テスト用一時ディレクトリの作成に失敗しました");
        let dir_as_config = temp_dir.path().join("config.toml");
        fs::create_dir(&dir_as_config).expect("ディレクトリの作成に失敗しました");
        let repo = ConfigRepository::new(
            dir_as_config
                .to_str()
                .expect("一時ファイルパスの文字列変換に失敗しました"),
        );

        let (_, failure) = repo.load_reporting();
        assert_eq!(failure, Some(ConfigLoadFailure::Read));
    }

    /// 読めなかった設定ファイルは、既定値で上書きされる前に `.invalid` へ退避される（#1290）。
    #[test]
    fn preserve_if_unreadable_copies_original_before_overwrite() {
        let temp_dir = tempfile::tempdir().expect("テスト用一時ディレクトリの作成に失敗しました");
        let file_path = temp_dir.path().join("config.toml");
        let broken = "language = \"ja\"\ninvalid_toml_content = [";
        fs::write(&file_path, broken).expect("テスト用 TOML 書き込みに失敗しました");
        let repo = ConfigRepository::new(
            file_path
                .to_str()
                .expect("一時ファイルパスの文字列変換に失敗しました"),
        );

        let (config, failure) = repo.load_reporting();
        let backup = repo
            .preserve_if_unreadable(failure)
            .expect("退避先が返るべき");

        // 退避先は元の名前 + `.invalid` で、中身は原本そのまま。
        assert_eq!(backup, temp_dir.path().join("config.toml.invalid"));
        assert_eq!(
            fs::read_to_string(&backup).expect("退避先を読めない"),
            broken
        );
        // `copy` なので原本もこの時点では残っている（続く save で上書きされる）。
        assert_eq!(
            fs::read_to_string(&file_path).expect("原本を読めない"),
            broken
        );

        // 退避後に既定を保存しても、退避先は書いた内容を保ったまま（実害の再現）。
        repo.save(&config).expect("設定の保存に失敗しました");
        assert_ne!(
            fs::read_to_string(&file_path).expect("原本を読めない"),
            broken,
            "既定で上書きされるからこそ退避に意味がある"
        );
        assert_eq!(
            fs::read_to_string(&backup).expect("退避先を読めない"),
            broken
        );
    }

    /// 読めた設定ファイルは退避しない（#1290）。
    ///
    /// 判定を呼び出し側に置くと正常な設定ファイルまで起動のたびに複製しかねないので、
    /// `preserve_if_unreadable` が失敗の有無で分岐することを固定する。
    #[test]
    fn preserve_if_unreadable_does_nothing_without_failure() {
        let temp_dir = tempfile::tempdir().expect("テスト用一時ディレクトリの作成に失敗しました");
        let file_path = temp_dir.path().join("config.toml");
        fs::write(&file_path, "language = \"ja\"\n").expect("テスト用 TOML 書き込みに失敗しました");
        let repo = ConfigRepository::new(
            file_path
                .to_str()
                .expect("一時ファイルパスの文字列変換に失敗しました"),
        );

        let (_, failure) = repo.load_reporting();
        assert_eq!(failure, None);
        assert!(repo.preserve_if_unreadable(failure).is_none());
        assert!(
            !temp_dir.path().join("config.toml.invalid").exists(),
            "読めた設定ファイルの複製を作ってはいけない"
        );
    }

    /// 退避に失敗したら、以降の `save` を止めて原本を残す（#1290）。
    ///
    /// 「`rename` ではなく `copy` だから原本は残る」は、直後の `save` が上書きしてしまえば
    /// 成立しない。退避先をディレクトリにして `fs::copy` を失敗させ、**原本が既定値で
    /// 壊されないこと**まで確かめる。
    #[test]
    fn save_is_refused_when_the_original_could_not_be_preserved() {
        let temp_dir = tempfile::tempdir().expect("テスト用一時ディレクトリの作成に失敗しました");
        let file_path = temp_dir.path().join("config.toml");
        let broken = "language = \"ja\"\nbroken = [";
        fs::write(&file_path, broken).expect("テスト用 TOML 書き込みに失敗しました");
        // 退避先をディレクトリにしておくと fs::copy は失敗する。
        fs::create_dir(temp_dir.path().join("config.toml.invalid"))
            .expect("退避先ディレクトリの作成に失敗しました");
        let repo = ConfigRepository::new(&file_path);

        let (config, failure) = repo.load_reporting();
        assert_eq!(failure, Some(ConfigLoadFailure::Parse));
        assert!(
            repo.preserve_if_unreadable(failure).is_none(),
            "退避は失敗するはず"
        );

        // 退避できていないので保存は拒否され、原本は書いたまま残る。
        assert!(
            repo.save(&config).is_err(),
            "退避できていないのに既定値で上書きしてはいけない"
        );
        assert_eq!(
            fs::read_to_string(&file_path).expect("原本を読めない"),
            broken
        );
    }

    /// 退避できたときは保存を止めない（上のガードが常時 ON にならないことの対照）。
    #[test]
    fn save_still_works_after_a_successful_preserve() {
        let temp_dir = tempfile::tempdir().expect("テスト用一時ディレクトリの作成に失敗しました");
        let file_path = temp_dir.path().join("config.toml");
        fs::write(&file_path, "broken = [").expect("テスト用 TOML 書き込みに失敗しました");
        let repo = ConfigRepository::new(&file_path);

        let (config, failure) = repo.load_reporting();
        assert!(repo.preserve_if_unreadable(failure).is_some());
        assert!(repo.save(&config).is_ok());
    }

    /// 「ファイルが無い」と「読めない」を `Path::exists()` で判定しない（#1290）。
    ///
    /// `exists()` は metadata 取得の失敗も `false` に潰すため、判定に使うと読めないだけの
    /// 既存ファイルが初回起動の正常系に化ける。ここでは欠損（`NotFound`）だけが `None` に
    /// なることを、読めないケース（`load_reporting_reports_read_failure`）と対で固定する。
    #[test]
    fn missing_file_is_the_only_non_failure() {
        let temp_dir = tempfile::tempdir().expect("テスト用一時ディレクトリの作成に失敗しました");
        let missing = temp_dir.path().join("nonexistent_config.toml");
        let repo = ConfigRepository::new(&missing);

        let (config, failure) = repo.load_reporting();
        assert_eq!(failure, None);
        assert_eq!(config.window.width, 1024);
        // 欠損では退避もしない（複製する原本が無い）。
        assert!(repo.preserve_if_unreadable(failure).is_none());
        assert!(
            !temp_dir
                .path()
                .join("nonexistent_config.toml.invalid")
                .exists()
        );
    }

    /// 退避先が既にある場合は新しいほうで上書きする（#1290）。
    #[test]
    fn preserve_if_unreadable_overwrites_existing_backup() {
        let temp_dir = tempfile::tempdir().expect("テスト用一時ディレクトリの作成に失敗しました");
        let file_path = temp_dir.path().join("config.toml");
        let backup_path = temp_dir.path().join("config.toml.invalid");
        fs::write(&backup_path, "# 前回の退避\n").expect("退避先の作成に失敗しました");
        fs::write(&file_path, "broken = [").expect("テスト用 TOML 書き込みに失敗しました");
        let repo = ConfigRepository::new(
            file_path
                .to_str()
                .expect("一時ファイルパスの文字列変換に失敗しました"),
        );

        let (_, failure) = repo.load_reporting();
        repo.preserve_if_unreadable(failure)
            .expect("退避先が返るべき");

        assert_eq!(
            fs::read_to_string(&backup_path).expect("退避先を読めない"),
            "broken = ["
        );
    }

    /// `config.toml.example` をそのままコピーした設定ファイルが実際に読めることを保証する
    /// （#1289）。example は `[window]` を含まず「空のままで構いません」と案内しているが、
    /// `AppConfig.window` が必須だった頃は**このファイルをコピーしただけで設定が丸ごと
    /// 無視されていた**（`language = "ja"` すら効かない）。
    ///
    /// 実ファイルを `include_str!` で取り込むため、example 側が後から必須フィールドを
    /// 欠く形へドリフトしてもここで止まる。
    #[test]
    fn test_config_example_loads_as_written() {
        let example = include_str!("../../config.toml.example");
        assert!(
            !example.contains("\n[window]"),
            "example が [window] を持つようになったらこのテストの前提を見直すこと"
        );

        let (_temp_file, repo) = setup_temp_config();
        fs::write(_temp_file.path(), example).expect("テスト用 TOML 書き込みに失敗しました");

        let config = repo.load();
        // example に書かれている値が実際に効いていること。
        assert_eq!(config.language, Some("ja".to_string()));
        let theme = config.theme.expect("[theme] が読めていない");
        assert_eq!(theme.mode, "system");
        // 書かれていない [window] は既定。
        assert_eq!(config.window.width, 1024);
    }

    /// registered_folders がインラインテーブルの配列としてまとめて書き出され、
    /// テーブル配列（`[[registered_folders]]`）にならないことを確認する。
    #[test]
    fn test_registered_folders_serialized_as_inline_array() {
        use crate::domain::config::RegisteredFolder;

        let mut config = AppConfig::default();
        let mut labeled = RegisteredFolder::new("C:\\Users\\user\\Documents".to_string());
        labeled.label = Some("ドキュメント".to_string());
        config.registered_folders = Some(vec![
            labeled,
            RegisteredFolder::new("D:\\Archive".to_string()),
        ]);

        let content = serialize_config(&config).expect("シリアライズに失敗しました");

        // テーブル配列形式にはならないこと。
        assert!(
            !content.contains("[[registered_folders]]"),
            "テーブル配列形式で出力されている: {content}"
        );
        // インライン配列としてまとめて記載されること。
        assert!(
            content.contains("registered_folders = ["),
            "インライン配列として出力されていない: {content}"
        );
        assert!(
            content.contains("{ path = 'C:\\Users\\user\\Documents', label = \"ドキュメント\" }")
        );
        assert!(content.contains("{ path = 'D:\\Archive' }"));
    }

    /// 新形式（インライン配列）で保存したファイルを再 load し、内容が往復することを確認する。
    #[test]
    fn test_registered_folders_inline_roundtrip() {
        use crate::domain::config::RegisteredFolder;

        let (_temp_file, repo) = setup_temp_config();
        let mut config = AppConfig::default();
        let mut labeled = RegisteredFolder::new("C:\\Projects".to_string());
        labeled.label = Some("Proj".to_string());
        config.registered_folders = Some(vec![
            labeled,
            RegisteredFolder::new("https://contoso.sharepoint.com/Shared%20Documents".to_string()),
        ]);
        repo.save(&config).expect("保存に失敗しました");

        let loaded = repo.load();
        let folders = loaded
            .registered_folders
            .expect("registered_folders should be present");
        assert_eq!(folders.len(), 2);
        assert_eq!(folders[0].path, "C:\\Projects");
        assert_eq!(folders[0].label, Some("Proj".to_string()));
        assert_eq!(
            folders[1].path,
            "https://contoso.sharepoint.com/Shared%20Documents"
        );
        assert_eq!(folders[1].label, None);
    }

    /// 旧形式（`[[registered_folders]]` テーブル配列）の設定ファイルも
    /// 後方互換で読み込めることを確認する。
    #[test]
    fn test_load_legacy_table_array_format() {
        let (_temp_file, repo) = setup_temp_config();
        let legacy_toml = "\
version = 1

[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true

[[registered_folders]]
path = 'C:\\Old\\Path'
label = \"旧\"

[[registered_folders]]
path = 'D:\\Another'
";
        fs::write(_temp_file.path(), legacy_toml).expect("テスト用 TOML 書き込みに失敗しました");

        let config = repo.load();
        let folders = config
            .registered_folders
            .expect("registered_folders should be present");
        assert_eq!(folders.len(), 2);
        assert_eq!(folders[0].path, "C:\\Old\\Path");
        assert_eq!(folders[0].label, Some("旧".to_string()));
        assert_eq!(folders[1].path, "D:\\Another");
        assert_eq!(folders[1].label, None);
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

    /// サブツリー一括適用（#485）の完了ハンドラの書き込みパスを、実 `ConfigRepository`
    /// （`load`=`toml::Value::try_into` 経路 + `save`）で丸ごと再現する統合テスト。
    /// 開始フォルダーの実効設定を解決 → 子孫 URL 群へ全置換適用 → save → 再 load で、
    /// 子孫エントリが実ファイル往復後も正しく復元されることを保証する（domain 単体の
    /// `toml::to_string` 往復とは別の実経路を検証する）。
    #[test]
    fn test_apply_view_props_subtree_roundtrip_via_repository() {
        use crate::domain::config::ViewProperties;
        use std::collections::BTreeMap;

        let (_temp_file, repo) = setup_temp_config();

        // 開始フォルダーだけにソート（size 降順）を設定して保存。
        let start = "file:///C:/tmp/vp485";
        let mut config = AppConfig::default();
        config.set_folder_sort(start.to_string(), "size".to_string(), true);
        repo.save(&config).expect("初期保存に失敗");

        // 完了ハンドラ相当: 実 load → 開始フォルダーの実効設定をスナップショット。
        let loaded = repo.load();
        let snapshot = loaded.resolved_view_properties(start);
        assert_eq!(snapshot.sort_role, Some("size".to_string()));
        assert_eq!(snapshot.sort_descending, Some(true));

        // 走査が集めた子孫 URL 群へ全置換適用（一部は既存の独自設定を持つ）。
        let descendants = [
            "file:///C:/tmp/vp485/sub1",
            "file:///C:/tmp/vp485/sub1/deep",
            "file:///C:/tmp/vp485/sub2",
        ];
        let mut config = loaded;
        // sub1 は事前に別設定（name 昇順 + 列幅）を持つ → 全置換で消える。
        config
            .folder_views
            .get_or_insert_with(BTreeMap::new)
            .insert(
                "file:///C:/tmp/vp485/sub1".to_string(),
                ViewProperties {
                    sort_role: Some("name".to_string()),
                    sort_descending: Some(false),
                    column_widths: Some(BTreeMap::from([("name".to_string(), 250)])),
                    ..Default::default()
                },
            );
        for url in descendants {
            config.apply_view_properties_to(url.to_string(), &snapshot);
        }
        repo.save(&config).expect("適用後保存に失敗");

        // 再 load で子孫が snapshot（size 降順）に揃い、旧 sub1 設定が消えていること。
        let reloaded = repo.load();
        for url in descendants {
            assert_eq!(
                reloaded.resolved_sort(url),
                Some(("size".to_string(), true)),
                "子孫 {url} は size 降順に揃うべき"
            );
            let entry = reloaded.folder_view(url).expect("子孫エントリが存在すべき");
            assert_eq!(entry, &snapshot, "エントリ全体が snapshot に一致");
        }
        // sub1 の旧列幅は全置換で消えている。
        assert_eq!(
            reloaded
                .folder_view("file:///C:/tmp/vp485/sub1")
                .and_then(|e| e.column_widths.as_ref()),
            None,
            "全置換で子孫の旧 column_widths は消える"
        );
        // 開始フォルダー自身は触っていない（子孫のみ適用）。
        assert_eq!(
            reloaded.resolved_sort(start),
            Some(("size".to_string(), true))
        );
    }
}
