//! Windows サインイン時の自動起動（スタートアップ登録、#1441）。
//!
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` の値 `NextFiler` に、実行ファイルの
//! 絶対パスを引用符付きで書き、[`TRAY_SWITCH`] を添える（#2191。トレイ格納が効く config なら
//! サインイン時に窓を出さず、既に動いていれば何もしない）。**config には持たず、このレジストリ
//! 値の有無が真実**——設定パネル（M3）がここを通じて直接読み書きする。
//!
//! 登録済みの値は設定パネルの OK のたびに今の実行ファイルで書き直される（#1441）ので、
//! スイッチを持たない古い値もそこで揃う。
//!
//! タスクマネージャーの「スタートアップ アプリ」で無効化された状態（`StartupApproved` 側の
//! 印）はここでは見ない。値そのものが在るかどうかだけを扱う。

use std::path::Path;

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::HKEY_CURRENT_USER;

use super::registry::RegKey;
use super::single_instance::TRAY_SWITCH;

/// スタートアップ登録の書き込み先（`HKCU` 配下）。
pub const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// 登録する値の名前。
pub const VALUE_NAME: &str = "NextFiler";

/// `Run` 値に書き込むコマンドライン。パスに空白を含みうるため引用符で囲み、サインイン時の
/// 起動であることを [`TRAY_SWITCH`] で伝える（#2191）。
pub fn run_command_line(exe: &Path) -> String {
    format!("\"{}\" {TRAY_SWITCH}", exe.display())
}

/// スタートアップ登録の読み書き抽象。設定パネルがテストで差し替えられるようにトレイトへ切る。
pub trait StartupRegistrar {
    /// 現在登録されているか。
    fn is_registered(&self) -> bool;
    /// 登録する / 解除する。
    fn set_registered(&self, on: bool) -> Result<(), String>;
}

/// `HKCU\...\Run` の値 `NextFiler` を扱う実装。
pub struct RunKeyRegistrar {
    subkey: String,
}

impl RunKeyRegistrar {
    /// 実際のスタートアップ登録先（[`RUN_SUBKEY`]）を扱うインスタンスを作る。
    pub fn new() -> Self {
        Self::at(RUN_SUBKEY)
    }

    /// サブキーを差し替えたインスタンスを作る（テスト用。**HKCU 配下限定**）。
    pub fn at(subkey: impl Into<String>) -> Self {
        Self {
            subkey: subkey.into(),
        }
    }
}

impl Default for RunKeyRegistrar {
    fn default() -> Self {
        Self::new()
    }
}

impl StartupRegistrar for RunKeyRegistrar {
    fn is_registered(&self) -> bool {
        RegKey::open(HKEY_CURRENT_USER, &self.subkey)
            .map(|key| key.value_exists(VALUE_NAME))
            .unwrap_or(false)
    }

    fn set_registered(&self, on: bool) -> Result<(), String> {
        if on {
            let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
            let command_line = run_command_line(&exe);
            let key = RegKey::open_for_write(HKEY_CURRENT_USER, &self.subkey)
                .map_err(|e| format!("failed to open/create {}: {e:?}", self.subkey))?;
            key.set_string(VALUE_NAME, &command_line)
        } else {
            // 解除はキーを作らない（作ってから値を消すのは無駄で、#2698 ではテストどうしの
            // 親キーの作成・削除の競合の片側にもなっていた）。キーが無い以外の失敗（アクセス
            // 拒否など）は失敗として返す——旧実装は開けなければ一律に成功扱いで、外したつもりの
            // 自動起動が残っても設定パネルは何も言わなかった。
            match RegKey::open_existing_for_write(HKEY_CURRENT_USER, &self.subkey) {
                Ok(key) => key.delete_value(VALUE_NAME),
                // キー自体が無ければ、その値も「無い」ので解除としては成功。
                Err(e) if e == ERROR_FILE_NOT_FOUND => Ok(()),
                Err(e) => Err(format!("failed to open {}: {e:?}", self.subkey)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::Win32::Foundation::ERROR_KEY_DELETED;
    use windows::Win32::System::Registry::RegDeleteKeyW;
    use windows::core::PCWSTR;

    /// テストが作ったサブキーを、成功・失敗を問わず片付ける RAII ガード。
    /// **実際の [`RUN_SUBKEY`] には決して触れない**（テスト専用のサブキーだけを対象にする）。
    struct CleanupGuard(String);

    impl Drop for CleanupGuard {
        fn drop(&mut self) {
            // 葉から親へ順に消す。親は他のテストの葉が残っていれば `RegDeleteKeyW` が
            // 失敗するだけで、最後に消した側が空になった親を片付ける（開発機に
            // `Software\NextFiler\Tests` を残さない）。`TEST_ROOT` より上は消さない。
            let mut subkey = self.0.as_str();
            loop {
                let w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
                unsafe {
                    let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()));
                }
                match subkey.rsplit_once('\\') {
                    Some((parent, _)) if parent.starts_with(TEST_ROOT) => subkey = parent,
                    _ => break,
                }
            }
        }
    }

    /// テスト専用サブキーの根。ガードが消すのはここまで（`Software\NextFiler` は残す）。
    const TEST_ROOT: &str = r"Software\NextFiler\Tests";

    /// 並列実行しても衝突しないテスト専用サブキー名を作る。
    fn unique_test_subkey() -> String {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        format!(
            r"{TEST_ROOT}\StartupRegistration\{}-{}",
            std::process::id(),
            n
        )
    }

    /// テスト専用サブキーの**葉を作る**。共有の親（`Tests` / `StartupRegistration`）は、別の
    /// テスト（同プロセスの並列実行でも、他 worktree の `cargo test` でも）の [`CleanupGuard`]
    /// が空になった時点で消すので、葉を作る途中で親を消されると `RegCreateKeyExW` は
    /// `ERROR_KEY_DELETED` で失敗する（#2698）。そのコードのときだけ作り直す。**ほかのコードは
    /// やり直さずに落とす**（見分けずにやり直すと本物の失敗を吸い込む）。
    ///
    /// 葉ができてしまえば、サブキーを持つ親は `RegDeleteKeyW` で消せないので、以後の
    /// `set_registered` / `is_registered` はこの競合に当たらない。
    ///
    /// やり直すたびに 1 行を標準エラーへ出す。`--nocapture` で数えれば、門番が実際に働いた
    /// 回数（＝これが無ければ落ちていた回数）を確かめられる。
    fn create_test_subkey(subkey: &str) {
        const MAX_ATTEMPTS: u32 = 100;
        for attempt in 1..=MAX_ATTEMPTS {
            match RegKey::open_for_write(HKEY_CURRENT_USER, subkey) {
                Ok(_) => return,
                Err(e) if e == ERROR_KEY_DELETED => {
                    eprintln!(
                        "create_test_subkey: ERROR_KEY_DELETED, retrying (attempt {attempt})"
                    );
                }
                Err(e) => panic!("failed to create test subkey {subkey}: {e:?}"),
            }
        }
        panic!("failed to create test subkey {subkey}: ERROR_KEY_DELETED {MAX_ATTEMPTS} times");
    }

    /// 引用符で囲んだ exe の後に `--tray` が付く（#2191）。スイッチが落ちると、サインインの
    /// たびに窓が前面へ出る #1441 の形へ戻る。
    #[test]
    fn run_command_line_quotes_the_exe_and_appends_the_tray_switch() {
        let exe = Path::new(r"C:\Program Files\NextFiler\nextfiler.exe");
        assert_eq!(
            run_command_line(exe),
            "\"C:\\Program Files\\NextFiler\\nextfiler.exe\" --tray"
        );
    }

    #[test]
    fn registering_writes_and_unregistering_removes_the_run_value() {
        let subkey = unique_test_subkey();
        let _cleanup = CleanupGuard(subkey.clone());
        create_test_subkey(&subkey);
        let registrar = RunKeyRegistrar::at(subkey.clone());

        assert!(!registrar.is_registered());

        registrar
            .set_registered(true)
            .expect("registration should succeed");
        assert!(registrar.is_registered());

        let expected = run_command_line(&std::env::current_exe().unwrap());
        let written = RegKey::open(HKEY_CURRENT_USER, &subkey)
            .expect("subkey should exist after registering")
            .read_string(VALUE_NAME)
            .expect("value should be readable");
        assert_eq!(written, expected);

        registrar
            .set_registered(false)
            .expect("unregistration should succeed");
        assert!(!registrar.is_registered());
    }

    #[test]
    fn unregistering_an_absent_value_is_ok() {
        let subkey = unique_test_subkey();
        let _cleanup = CleanupGuard(subkey.clone());
        create_test_subkey(&subkey);
        let registrar = RunKeyRegistrar::at(subkey);

        assert!(registrar.set_registered(false).is_ok());
    }

    /// キーが無いときの解除は成功し、**キーを作らない**（#2698）。`RegCreateKeyExW` へ
    /// 戻ると、解除のたびに空のキーが生まれ、テストでは親キーの削除との競合の片側になる。
    #[test]
    fn unregistering_does_not_create_the_key() {
        let subkey = unique_test_subkey();
        let _cleanup = CleanupGuard(subkey.clone());
        let registrar = RunKeyRegistrar::at(subkey.clone());

        assert!(registrar.set_registered(false).is_ok());
        assert!(
            RegKey::open(HKEY_CURRENT_USER, &subkey).is_none(),
            "unregistering must not create {subkey}"
        );
    }
}
