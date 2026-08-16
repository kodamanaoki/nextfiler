//! テストが被テストへ渡す一時ファイルを、**その兄弟ごと**回収できる形で作る（#1708）。
//!
//! # なぜ `NamedTempFile` ではないか
//!
//! [`tempfile::NamedTempFile`] の `Drop` が消すのは**その 1 ファイルだけ**で、しかも
//! `NamedTempFile::new()` はそれを `%TEMP%` **直下**に置く。被テストが同じ場所へ別の名前で
//! 書いたものは誰の所有でもなく、テストが終わっても残り続ける。
//!
//! 実際に残っていたのが [`ConfigRepository`] の兄弟で、設定ファイルのパスへ文字列として
//! suffix を足した `<path>.bak` / `<path>.bak.tmp`（`write_backup`）と `<path>.invalid`
//! （`preserve_unreadable`）を作る。`cargo test` 1 回につき 6 個増え、気付いた時点で
//! `%TEMP%` 直下に 4,613 個溜まっていた。**赤くならない欠陥なので、緑を何回回しても
//! 検出できない。**
//!
//! # 規則
//!
//! **テストが被テストへ渡すパスは、テストが所有するディレクトリの中に置く。** 渡した先が
//! 兄弟を書くかどうかは、渡す側からは見えない。一時**ディレクトリ**を所有すれば、兄弟も
//! 同じディレクトリに生まれて [`tempfile::TempDir`] の `Drop` が丸ごと回収する。
//!
//! この規則は `tests/temp_file_ownership_test.rs` が走査で縛っている（引数なしの
//! `NamedTempFile::new()` を 1 件も許さない）。置き場所を呼び出し側が決める
//! `NamedTempFile::new_in(dir)` は対象外——`%TEMP%` 直下には出ないため、本番コードの
//! `settings_archive` / `tag_repository` はそのままでよい。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::infrastructure::config_repository::ConfigRepository;

/// 一時ディレクトリごと所有する 1 つのファイル。
///
/// 被テストが `<path>` の兄弟を作っても、ディレクトリの `Drop` が一緒に片付ける。
pub struct TempFile {
    /// 読まないが、[`TempFile`] と寿命を揃えるために持つ。これが落ちた時点で
    /// `path` の指す先はディレクトリごと消える。
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl TempFile {
    /// 一時ディレクトリの中へ `name` のファイルを作り、`contents` を書く。
    ///
    /// 名前を呼び出し側が決めるのは、被テストが拡張子や末尾を見る場合があるため
    /// （`ConfigRepository` の兄弟は `config.toml.bak` であって `config.bak` ではない）。
    pub fn with_contents(name: &str, contents: impl AsRef<[u8]>) -> Self {
        let dir = tempfile::tempdir().expect("テスト用一時ディレクトリの作成に失敗しました");
        let path = dir.path().join(name);
        fs::write(&path, contents).expect("テスト用一時ファイルの書き込みに失敗しました");
        Self { _dir: dir, path }
    }

    /// ファイルそのもののパス。ディレクトリではない。
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// [`ConfigRepository`] に渡すための一時 `config.toml` と、それを含むディレクトリ。
///
/// 中身は**空**で作る。`NamedTempFile` を使っていた頃と同じ「存在するが空」の状態で、
/// 最初の `save` が `.bak` を作る経路（`back_up_before_overwrite`）もそのまま通る。
pub struct TempConfig {
    file: TempFile,
}

impl TempConfig {
    pub fn new() -> Self {
        Self {
            file: TempFile::with_contents("config.toml", b""),
        }
    }

    /// 設定ファイルのパス。テストが中身を仕込むときはここへ書く。
    pub fn path(&self) -> &Path {
        self.file.path()
    }

    /// このファイルを読み書きする [`ConfigRepository`]。
    ///
    /// **呼ぶたびに別のインスタンスを返す。** `ConfigRepository` は「この起動で `.bak` を
    /// 取ったか」（`backup_taken`）と「保存を止めたか」（`save_blocked`）をインスタンスに
    /// 持つので、同じ状態を見たいテストは 1 つを作って共有すること。
    pub fn repository(&self) -> ConfigRepository {
        ConfigRepository::new(self.path())
    }

    /// `WindowState` などが要求する共有参照の形。[`repository`](Self::repository) と同じく
    /// 呼ぶたびに新しく作る。
    pub fn shared(&self) -> Arc<ConfigRepository> {
        Arc::new(self.repository())
    }
}

impl Default for TempConfig {
    fn default() -> Self {
        Self::new()
    }
}
