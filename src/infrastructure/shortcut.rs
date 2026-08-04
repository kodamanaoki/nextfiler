//! Windows ショートカット（`.lnk`）の生成（#590）と参照先の解決（#1054）。
//!
//! [`ShortcutResolver`] の実装（[`NativeShortcutResolver`]）はリンクファイル全般の入口でもあり、
//! `.url`（インターネットショートカット、#1055）は
//! [`crate::infrastructure::internet_shortcut`] へ振り分ける。
//!
//! `IShellLinkW` で対象パスを指す `.lnk` を作り、`IPersistFile::Save` で保存する。逆向きに
//! `IPersistFile::Load` + `IShellLinkW::Resolve` で既存の `.lnk` が指す先を読み取る。COM
//! （アパートメントスレッド）初期化済みのスレッドから呼ぶこと（ジョブ実行スレッドは `ComGuard`
//! で初期化済み、UI スレッドは `OleInitialize` 済み）。
//!
//! シェル API へ渡せるのはローカル物理パスだけ（クラウド／アーカイブの URL 形パスは不可）
//! なので、それ以外の FS 上のリンクファイルは
//! [`ShortcutResolver::resolve_remote`] が `open_read()` → 一時ファイル → 同じ解釈、という
//! 経路で扱う（#1062）。

use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::domain::shortcut::{LinkKind, ShortcutResolver, ShortcutTarget};
use crate::infrastructure::temp_spill::spill_to_temp;
use std::ffi::OsStr;
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{
    IShellLinkW, SLGP_UNCPRIORITY, SLR_NO_UI, SLR_NOUPDATE, ShellLink,
};
use windows::core::{Interface, PCWSTR};

/// NUL 終端のワイド文字列へ変換する。
fn wide(s: &OsStr) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_wide().collect();
    v.push(0);
    v
}

/// `target` を指すショートカット `.lnk` を `lnk_path` に作成する。作業ディレクトリは対象の親へ設定する。
pub fn create_shortcut(target: &Path, lnk_path: &Path) -> Result<(), AppError> {
    let target_w = wide(target.as_os_str());
    let lnk_w = wide(lnk_path.as_os_str());
    let to_err =
        |e: windows::core::Error| AppError::InternalError(format!("ショートカット作成失敗: {e}"));
    unsafe {
        let link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(to_err)?;
        link.SetPath(PCWSTR(target_w.as_ptr())).map_err(to_err)?;
        if let Some(parent) = target.parent() {
            let dir_w = wide(parent.as_os_str());
            let _ = link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr()));
        }
        let persist: IPersistFile = link.cast().map_err(to_err)?;
        persist.Save(PCWSTR(lnk_w.as_ptr()), true).map_err(to_err)?;
    }
    Ok(())
}

/// `IShellLinkW::Resolve` に渡すタイムアウト（ミリ秒）。
///
/// `SLR_NO_UI` は上位 16bit をタイムアウトとして解釈し、0 なら既定の 3000ms になる。解決は
/// 背景ジョブで走るので UI は止まらないが、応答しない参照先で待ち続けても得るものは無いため
/// 短めに切る。
const RESOLVE_TIMEOUT_MS: u32 = 1000;

/// `GetPath` 用バッファ長。`.lnk` が保持する参照先は実質 `MAX_PATH` 止まりだが、
/// 長い UNC パスに備えて広めに取る（`GetPath` は `cch` を超えて書かない）。
const PATH_BUF_LEN: usize = 1024;

/// リンクファイルの [`ShortcutResolver`] 実装。`.lnk` は `IShellLinkW`（#1054）、`.url` は
/// INI テキストの読み取り（#1055）へ振り分ける。
///
/// 参照先の実体確認（`std::fs::metadata`）やリンクファイルの読み取りを含むため、応答しない
/// ネットワーク共有では長時間ブロックしうる。UI スレッドではなく背景ジョブから呼ぶこと。
pub struct NativeShortcutResolver;

impl ShortcutResolver for NativeShortcutResolver {
    fn resolve(&self, link_path: &Path) -> ShortcutTarget {
        let is_url = link_path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("url"));
        if is_url {
            crate::infrastructure::internet_shortcut::resolve_internet_shortcut(link_path)
        } else {
            resolve_shortcut(link_path)
        }
    }

    fn resolve_remote(
        &self,
        fs: &dyn FileSystem,
        link_path: &Path,
        kind: LinkKind,
    ) -> ShortcutTarget {
        let Some(bytes) = read_link_bytes(fs, link_path) else {
            return ShortcutTarget::Unresolved;
        };
        // 名前は `LinkKind` 由来の固定値だけで組み立てる（表示名は使わない）。
        let (_guard, temp_path) = match spill_to_temp(&bytes, "link", kind.extension()) {
            Ok(spilled) => spilled,
            Err(error) => {
                log::debug!("failed to spill remote link file to temp: {error}");
                return ShortcutTarget::Unresolved;
            }
        };
        match kind {
            // リモートでは一般 Web URL も結果として持ち帰る（`.url` 自体をシェルへ渡せないので
            // `Unresolved` に落とすとリンク先ではなく `.url` 項目その物が開いてしまう）。
            LinkKind::Internet => {
                crate::infrastructure::internet_shortcut::resolve_remote_internet_shortcut(
                    &temp_path,
                )
            }
            // 参照先がファイルでも一時コピーの `.lnk` は実行できない（`ShellExecuteW` は非同期に
            // 戻るため、直後に消える一時ディレクトリとレースする）。解決後のパスを返して
            // 呼び出し側に直接実行させる。
            LinkKind::Shell => resolve_lnk(&temp_path, FileTargetMode::ExecuteTarget),
        }
    }
}

/// リモート実体を一時ファイルへ落とすときに扱う最大バイト数。
///
/// 実物の `.lnk` は数 KB、`.url` は数百バイト。上限を設けるのは、拡張子だけ `.lnk` の巨大
/// ファイルを掴まされたときにクラウドから丸ごと引かない／アーカイブから丸ごと展開しないため。
const MAX_REMOTE_LINK_BYTES: u64 = 1024 * 1024;

/// リンクファイルの実体を [`MAX_REMOTE_LINK_BYTES`] まで読む。読めない／上限超過なら `None`
/// （＝呼び出し側は `Unresolved` として従来経路へ落とす）。
///
/// 上限は 2 段で効かせる。
///
/// 1. **`get_item()` のサイズによる事前判定**（読みに行かずに済む速い経路）。ここで弾ければ
///    クラウドへのダウンロード要求も、アーカイブの展開も起こさない。
/// 2. **[`FileSystem::open_read_bounded`] による読み取り量の上限**。申告サイズは信用できない
///    （zip はヘッダーの申告を見ずに読み切り、`.gz` の ISIZE は 2^32 の剰余、単体圧縮の
///    `.bz2` / `.xz` / `.zst` / `.lz4` は列挙サイズが `0`）ため、非ゼロだが実際より小さい申告は
///    前段を素通りする。`open_read()` + `take()` では手遅れになる FS があるので（アーカイブは
///    エントリ全体を展開してから `Cursor` を返す）、上限は FS 側の入口に渡す（#1091）。
///
/// **サイズ `0` は拒否しない。** `FileItem::size` に「不明」を表す値が無く `0` が代用される
/// （単体圧縮の `.bz2` / `.xz` / `.zst` / `.lz4` は
/// [`GzArchiveProvider`](crate::infrastructure::gz_provider) 等が `size = 0` で列挙する）が、
/// 2. で展開量を抑えられるので読みに行っても安全で、そうしたアーカイブ直下のリンクファイルも
/// 解決できる。
///
/// `get_item()` が失敗する（未ログイン・項目が無い・API エラー）ときは読みに行かず `None`。
fn read_link_bytes(fs: &dyn FileSystem, link_path: &Path) -> Option<Vec<u8>> {
    match fs.get_item(link_path) {
        Ok(item) if item.size > MAX_REMOTE_LINK_BYTES => {
            log::debug!(
                "remote link file {} is {} bytes, over the {MAX_REMOTE_LINK_BYTES} byte cap; falling back",
                link_path.display(),
                item.size
            );
            return None;
        }
        Ok(_) => {}
        Err(error) => {
            log::debug!(
                "failed to stat remote link file {}: {error}",
                link_path.display()
            );
            return None;
        }
    }
    // 上限 + 1 バイトまで読み、読めてしまったら超過と判定する。
    let mut reader = match fs.open_read_bounded(link_path, MAX_REMOTE_LINK_BYTES + 1) {
        Ok(reader) => reader,
        Err(error) => {
            log::debug!(
                "failed to read remote link file {}: {error}",
                link_path.display()
            );
            return None;
        }
    };
    let mut buf = Vec::new();
    if let Err(error) = reader.read_to_end(&mut buf) {
        log::debug!(
            "failed to read remote link file {}: {error}",
            link_path.display()
        );
        return None;
    }
    if buf.len() as u64 > MAX_REMOTE_LINK_BYTES {
        log::debug!(
            "remote link file {} exceeds {MAX_REMOTE_LINK_BYTES} bytes; falling back",
            link_path.display()
        );
        return None;
    }
    Some(buf)
}

/// `lnk_path` が指す `.lnk` の参照先を解決する（#1054）。
///
/// `Resolve` には **`SLR_NO_UI` が必須**。付けないと参照先が見つからないときにシェルの修復
/// ダイアログが出て、UI スレッドが操作待ちで固まる。`SLR_NOUPDATE` は追跡情報の書き戻しによる
/// `.lnk` の更新を避けるため。
///
/// `GetPath` は名前空間項目を指す `.lnk` に対して S_FALSE（＝成功扱い）で空文字を返すので、
/// HRESULT ではなくバッファの内容で判定する。
///
/// ディレクトリ／ファイル／リンク切れの判定は **`Resolve` の戻り値ではなく参照先の実体**で行う。
/// `Resolve` は追跡による参照先の更新が仕事で、失敗しても `GetPath` は保存済みのパスを返す。
/// 戻り値で切ると、追跡が効かなかっただけで実体はある `.lnk` をリンク切れ扱いして開けなくなる。
pub fn resolve_shortcut(lnk_path: &Path) -> ShortcutTarget {
    resolve_lnk(lnk_path, FileTargetMode::ExecuteLink)
}

/// ファイル参照先を「どう実行させるか」。`.lnk` の**置き場所**で決まる（#1062）。
enum FileTargetMode {
    /// `.lnk` 自体をシェルで実行する（引数・作業ディレクトリ・表示状態が効く）。
    /// シェルへパスを渡せるローカル物理パス上の `.lnk` 用。
    ExecuteLink,
    /// 解決後の参照先パスを直接実行する。リモート FS 上の `.lnk` はシェルへ渡せないため、
    /// こちらを使う（引数・作業ディレクトリは失われる）。
    ExecuteTarget,
}

/// `.lnk` の参照先を読み、実体の種別で行き先を決める。
fn resolve_lnk(lnk_path: &Path, file_mode: FileTargetMode) -> ShortcutTarget {
    let Some(target) = read_link_target(lnk_path) else {
        return ShortcutTarget::Unresolved;
    };
    match std::fs::metadata(&target) {
        Ok(meta) if meta.is_dir() => ShortcutTarget::Directory(target),
        Ok(_) => match file_mode {
            FileTargetMode::ExecuteLink => ShortcutTarget::File,
            FileTargetMode::ExecuteTarget => ShortcutTarget::LocalFile(target),
        },
        Err(_) => ShortcutTarget::Broken(target.display().to_string()),
    }
}

/// `.lnk` が指す参照先パスを読む。`.lnk` として読めない場合とパスを持たない場合は `None`。
///
/// 参照先の**種別判定は行わない**（[`resolve_lnk`] の仕事）。ホーム画面の「最近のファイル」
/// （#681）はシェルの Recent フォルダーに並ぶ `.lnk` の参照先だけが欲しいので、ここを直接使う。
///
/// COM 初期化済みかつ **UI スレッド以外**から呼ぶこと。`Resolve` は参照先が応答しない共有で
/// [`RESOLVE_TIMEOUT_MS`] まで待つ。
pub(crate) fn read_link_target(lnk_path: &Path) -> Option<PathBuf> {
    let lnk_w = wide(lnk_path.as_os_str());
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        // 読み取り専用で開く。`.lnk` でないファイルはここで失敗する。
        persist.Load(PCWSTR(lnk_w.as_ptr()), STGM_READ).ok()?;

        // 参照先が移動していれば追跡して更新する。失敗しても保存済みのパスは読めるので無視する。
        let flags = (SLR_NO_UI.0 | SLR_NOUPDATE.0) as u32 | (RESOLVE_TIMEOUT_MS << 16);
        let _ = link.Resolve(HWND::default(), flags);

        let mut buf = vec![0u16; PATH_BUF_LEN];
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_UNCPRIORITY.0 as u32)
            .ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if len == 0 {
            // 名前空間項目（「コントロール パネル」等）を指す `.lnk`。パスが無いので判定できない。
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::MockFileSystem;
    use std::sync::Arc;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

    /// テストスレッドで COM を初期化して `f` を実行する（既に初期化済みなら S_FALSE で無害）。
    fn with_com<T>(f: impl FnOnce() -> T) -> T {
        unsafe {
            let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let result = f();
            if initialized {
                CoUninitialize();
            }
            result
        }
    }

    #[test]
    fn creates_lnk_file_pointing_to_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        std::fs::write(&target, b"hi").unwrap();
        let lnk = dir.path().join("target.txt - shortcut.lnk");

        with_com(|| {
            let r = create_shortcut(&target, &lnk);
            assert!(r.is_ok(), "create_shortcut failed: {r:?}");
            assert!(lnk.exists(), ".lnk が作成されていない");
        });
    }

    /// 作成 → 解決のラウンドトリップ。ファイル参照先は `File`（＝解決後のパスではなく
    /// `.lnk` 自体を実行させるため、パスを返さない）。
    #[test]
    fn resolves_shortcut_to_file_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        std::fs::write(&target, b"hi").unwrap();
        let lnk = dir.path().join("target.txt - shortcut.lnk");

        with_com(|| {
            create_shortcut(&target, &lnk).expect("create_shortcut failed");
            assert_eq!(resolve_shortcut(&lnk), ShortcutTarget::File);
        });
    }

    /// ディレクトリ参照先は解決後のパスつきで返る（ペイン内遷移の宛先になる）。
    #[test]
    fn resolves_shortcut_to_directory_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("sub");
        std::fs::create_dir(&target).unwrap();
        let lnk = dir.path().join("sub - shortcut.lnk");

        with_com(|| {
            create_shortcut(&target, &lnk).expect("create_shortcut failed");
            match resolve_shortcut(&lnk) {
                ShortcutTarget::Directory(resolved) => {
                    // シェルは大文字小文字を正規化しうるので比較は正規化後のパスで行う。
                    assert_eq!(
                        resolved.canonicalize().unwrap(),
                        target.canonicalize().unwrap()
                    );
                }
                other => panic!("ディレクトリ参照先として解決されるべき: {other:?}"),
            }
        });
    }

    /// 参照先を消した `.lnk` は `Broken`。呼び出し側がシェルへ渡さずに通知できるよう、
    /// `Unresolved`（＝従来経路へフォールバック）とは区別する。
    #[test]
    fn resolves_broken_shortcut_as_broken() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("gone.txt");
        std::fs::write(&target, b"hi").unwrap();
        let lnk = dir.path().join("gone.txt - shortcut.lnk");

        with_com(|| {
            create_shortcut(&target, &lnk).expect("create_shortcut failed");
            std::fs::remove_file(&target).unwrap();
            match resolve_shortcut(&lnk) {
                ShortcutTarget::Broken(shown) => {
                    assert!(
                        shown.contains("gone.txt"),
                        "通知に出す参照先パスを含むべき: {shown}"
                    );
                }
                other => panic!("リンク切れとして解決されるべき: {other:?}"),
            }
        });
    }

    /// リゾルバーは拡張子で `.lnk` と `.url` を振り分ける（#1055）。`.url` を `IShellLinkW` へ
    /// 渡すと必ず `Load` で失敗し、クラウドの `.url` が永久に開けなくなる。
    #[test]
    fn dispatches_url_files_to_internet_shortcut_reader() {
        let dir = tempfile::tempdir().unwrap();
        let url_file = dir.path().join("team.url");
        std::fs::write(
            &url_file,
            "[InternetShortcut]\r\nURL=https://www.dropbox.com/home/Projects\r\n",
        )
        .unwrap();

        with_com(|| {
            assert!(
                matches!(
                    NativeShortcutResolver.resolve(&url_file),
                    ShortcutTarget::Location(_)
                ),
                "`.url` は INI 読み取りへ振り分けられるべき"
            );
        });
    }

    /// リモート FS 上のリンクファイルを、指定した中身で配信するモックを作る（#1062）。
    ///
    /// パスはクラウド相当の URL 形にする（`IPersistFile::Load` へは渡せない形）。
    fn remote_fs_serving(path: &str, bytes: Vec<u8>) -> Arc<MockFileSystem> {
        let fs = Arc::new(MockFileSystem::new(vec![path]));
        fs.set_read_data(PathBuf::from(path), bytes);
        fs
    }

    /// `get_item()` のサイズを常に `0`（＝「不明」の代用値）で返す FS。中身は内側の
    /// `MockFileSystem` が配信する。単体圧縮アーカイブ（`.bz2` / `.xz` / `.zst` / `.lz4`）の
    /// 列挙を模す（#1091）。
    struct ZeroSizedFs(Arc<MockFileSystem>);

    impl FileSystem for ZeroSizedFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn crate::domain::file_system::ListingSink,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            self.0.list_directory(path, sink, cancel)
        }

        fn exists(&self, path: &Path) -> bool {
            self.0.exists(path)
        }

        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.0.list_drives()
        }

        fn get_item(&self, path: &Path) -> Result<crate::domain::FileItem, AppError> {
            let mut item = self.0.get_item(path)?;
            item.size = 0;
            Ok(item)
        }

        fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.0.open_read(path)
        }

        fn open_read_bounded(
            &self,
            path: &Path,
            limit: u64,
        ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.0.open_read_bounded(path, limit)
        }
    }

    /// クラウド上の `.lnk` がフォルダーを指していたら、一時ファイル経由で解決して
    /// `Directory` を返す（#1062）。パスを直接 `IPersistFile::Load` へ渡す経路では解決できない。
    #[test]
    fn resolves_remote_shortcut_to_directory_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("sub");
        std::fs::create_dir(&target).unwrap();
        let lnk = dir.path().join("sub - shortcut.lnk");

        with_com(|| {
            create_shortcut(&target, &lnk).expect("create_shortcut failed");
            let remote = "https://contoso.sharepoint.com/sites/T/Docs/sub.lnk";
            let fs = remote_fs_serving(remote, std::fs::read(&lnk).unwrap());

            match NativeShortcutResolver.resolve_remote(
                fs.as_ref(),
                Path::new(remote),
                LinkKind::Shell,
            ) {
                ShortcutTarget::Directory(resolved) => assert_eq!(
                    resolved.canonicalize().unwrap(),
                    target.canonicalize().unwrap()
                ),
                other => panic!("ディレクトリ参照先として解決されるべき: {other:?}"),
            }
        });
    }

    /// リモート上の `.lnk` のファイル参照先は**パス付き**で返す（#1062）。
    ///
    /// `File`（＝`.lnk` 自体を実行）を返すと、シェルへ渡せない `https://…` を実行しようとして
    /// 無反応になる。
    #[test]
    fn resolves_remote_shortcut_to_local_file_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        std::fs::write(&target, b"hi").unwrap();
        let lnk = dir.path().join("target.txt - shortcut.lnk");

        with_com(|| {
            create_shortcut(&target, &lnk).expect("create_shortcut failed");
            let remote = "https://contoso.sharepoint.com/sites/T/Docs/target.lnk";
            let fs = remote_fs_serving(remote, std::fs::read(&lnk).unwrap());

            match NativeShortcutResolver.resolve_remote(
                fs.as_ref(),
                Path::new(remote),
                LinkKind::Shell,
            ) {
                ShortcutTarget::LocalFile(resolved) => assert_eq!(
                    resolved.canonicalize().unwrap(),
                    target.canonicalize().unwrap()
                ),
                other => panic!("参照先パス付きで返すべき: {other:?}"),
            }
        });
    }

    /// クラウド上の `.lnk` は作成マシン固有のローカルパスを指していることが多く、リンク切れが
    /// 常態（#1062 の注意点）。参照先パス付きの `Broken` にしてトーストで知らせる。
    #[test]
    fn resolves_remote_shortcut_with_missing_target_as_broken() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("gone.txt");
        std::fs::write(&target, b"hi").unwrap();
        let lnk = dir.path().join("gone.txt - shortcut.lnk");

        with_com(|| {
            create_shortcut(&target, &lnk).expect("create_shortcut failed");
            let bytes = std::fs::read(&lnk).unwrap();
            std::fs::remove_file(&target).unwrap();
            let remote = "https://contoso.sharepoint.com/sites/T/Docs/gone.lnk";
            let fs = remote_fs_serving(remote, bytes);

            match NativeShortcutResolver.resolve_remote(
                fs.as_ref(),
                Path::new(remote),
                LinkKind::Shell,
            ) {
                ShortcutTarget::Broken(shown) => assert!(
                    shown.contains("gone.txt"),
                    "通知に出す参照先パスを含むべき: {shown}"
                ),
                other => panic!("リンク切れとして解決されるべき: {other:?}"),
            }
        });
    }

    /// リモート上の `.url` も同じ経路（一時ファイル）で読む（#1062）。`.lnk` と読み方が違うので
    /// `LinkKind` で振り分けられていることの確認。
    #[test]
    fn resolves_remote_internet_shortcut() {
        with_com(|| {
            let remote = "https://contoso.sharepoint.com/sites/T/Docs/team.url";
            let fs = remote_fs_serving(
                remote,
                b"[InternetShortcut]\r\nURL=https://www.dropbox.com/home/Projects\r\n".to_vec(),
            );

            assert!(
                matches!(
                    NativeShortcutResolver.resolve_remote(
                        fs.as_ref(),
                        Path::new(remote),
                        LinkKind::Internet
                    ),
                    ShortcutTarget::Location(_)
                ),
                "`.url` は INI 読み取りへ振り分けられるべき"
            );
        });
    }

    /// 上限を超えるファイルは `Unresolved`（＝従来経路）へ落とす（#1062）。
    ///
    /// 申告サイズで弾ける場合は **`open_read*()` を呼ぶ前**に諦める（クラウドへのダウンロード
    /// 要求もアーカイブの展開も起こさない速い経路）。
    #[test]
    fn falls_back_without_opening_oversized_link_file() {
        with_com(|| {
            let remote = "archive://links.zip/huge.lnk";
            let fs = remote_fs_serving(remote, vec![0u8; (MAX_REMOTE_LINK_BYTES + 1) as usize]);

            assert_eq!(
                NativeShortcutResolver.resolve_remote(
                    fs.as_ref(),
                    Path::new(remote),
                    LinkKind::Shell
                ),
                ShortcutTarget::Unresolved,
                "上限超過は従来経路へ落とすべき"
            );
            assert!(
                !fs.get_calls().iter().any(|c| matches!(
                    c,
                    crate::tests::mocks::file_system_mock::CallLog::OpenRead(_)
                        | crate::tests::mocks::file_system_mock::CallLog::OpenReadBounded(_, _)
                )),
                "上限超過なら読みに行く前に諦めるべき: {:?}",
                fs.get_calls()
            );
        });
    }

    /// 読むときは **`open_read_bounded()` に上限を渡す**（#1091）。
    ///
    /// 申告サイズは信用できない（zip はヘッダーを見ずに読み切り、`.gz` の ISIZE は 2^32 の
    /// 剰余）。`open_read()` してから読み側で `take()` しても、アーカイブはエントリ全体を
    /// 展開してから `Cursor` を返すため手遅れになる。
    #[test]
    fn reads_link_file_through_bounded_entry_point() {
        with_com(|| {
            let remote = "archive://links.zip/team.url";
            let fs = remote_fs_serving(
                remote,
                b"[InternetShortcut]\r\nURL=https://example.com/\r\n".to_vec(),
            );

            let _ = NativeShortcutResolver.resolve_remote(
                fs.as_ref(),
                Path::new(remote),
                LinkKind::Internet,
            );

            assert!(
                fs.get_calls().iter().any(|c| matches!(
                    c,
                    crate::tests::mocks::file_system_mock::CallLog::OpenReadBounded(
                        _,
                        limit
                    ) if *limit == MAX_REMOTE_LINK_BYTES + 1
                )),
                "上限 + 1 を FS 側の入口へ渡すべき: {:?}",
                fs.get_calls()
            );
            assert!(
                !fs.get_calls().iter().any(|c| matches!(
                    c,
                    crate::tests::mocks::file_system_mock::CallLog::OpenRead(_)
                )),
                "上限なしの open_read() を使ってはならない: {:?}",
                fs.get_calls()
            );
        });
    }

    /// **サイズ 0（＝「不明」の代用値）でも読みに行く**（#1091）。
    ///
    /// 単体圧縮の `.bz2` / `.xz` / `.zst` / `.lz4` は `GzArchiveProvider` 等が `size = 0` で
    /// 列挙する。上限は `open_read_bounded()` が展開量そのもので効かせるため、0 を理由に
    /// 諦める必要は無く、そうしたアーカイブ直下のリンクファイルも解決できる。
    #[test]
    fn resolves_link_file_when_size_is_unknown_zero() {
        with_com(|| {
            let remote = "archive://single.bz2/team.url";
            let fs = Arc::new(MockFileSystem::new(vec![remote]));
            // `get_item()` のサイズは 0 のまま（read_data を後から差し替えても size は
            // read_data 由来なので、ここでは中身を入れつつ 0 サイズ FS を模す代わりに
            // ZeroSizedFs で包む）。
            fs.set_read_data(
                PathBuf::from(remote),
                b"[InternetShortcut]\r\nURL=https://example.com/\r\n".to_vec(),
            );
            let fs = Arc::new(ZeroSizedFs(fs));

            assert!(
                matches!(
                    NativeShortcutResolver.resolve_remote(
                        fs.as_ref(),
                        Path::new(remote),
                        LinkKind::Internet
                    ),
                    ShortcutTarget::WebUrl(_)
                ),
                "サイズ不明（0）でも解決すべき"
            );
        });
    }

    /// サイズを引けない（未ログイン・項目が無い・API エラー）ときも読みに行かない（#1062）。
    #[test]
    fn falls_back_without_opening_when_size_is_unknown() {
        with_com(|| {
            let remote = "https://contoso.sharepoint.com/sites/T/Docs/x.lnk";
            let fs = Arc::new(MockFileSystem::new(vec![remote]));
            fs.set_should_fail(true);

            assert_eq!(
                NativeShortcutResolver.resolve_remote(
                    fs.as_ref(),
                    Path::new(remote),
                    LinkKind::Shell
                ),
                ShortcutTarget::Unresolved
            );
            assert!(
                !fs.get_calls().iter().any(|c| matches!(
                    c,
                    crate::tests::mocks::file_system_mock::CallLog::OpenRead(_)
                )),
                "サイズを確かめられないなら読みに行かないべき: {:?}",
                fs.get_calls()
            );
        });
    }

    /// リモート `.url` が一般 Web URL を指していたら、その URL を持ち帰る（#1062）。
    ///
    /// `Unresolved` に落とすと従来経路が開くのは `.url` 項目その物（クラウドならその
    /// `browser_url()`、アーカイブなら「開く先が無い」）で、リンク先へ到達できない。
    #[test]
    fn resolves_remote_internet_shortcut_to_web_url() {
        with_com(|| {
            let remote = "archive://links.zip/site.url";
            let fs = remote_fs_serving(
                remote,
                b"[InternetShortcut]\r\nURL=https://example.com/docs\r\n".to_vec(),
            );

            assert_eq!(
                NativeShortcutResolver.resolve_remote(
                    fs.as_ref(),
                    Path::new(remote),
                    LinkKind::Internet
                ),
                ShortcutTarget::WebUrl("https://example.com/docs".to_string())
            );
        });
    }

    /// Web リンクでないスキームは持ち帰らない（従来経路へ）。解析結果をこちらから
    /// `ShellExecuteW` へ渡すのは `http` / `https` に限る。
    #[test]
    fn falls_back_for_non_web_scheme_in_remote_internet_shortcut() {
        with_com(|| {
            let remote = "archive://links.zip/evil.url";
            let fs = remote_fs_serving(
                remote,
                b"[InternetShortcut]\r\nURL=file:///C:/Windows/System32\r\n".to_vec(),
            );

            assert_eq!(
                NativeShortcutResolver.resolve_remote(
                    fs.as_ref(),
                    Path::new(remote),
                    LinkKind::Internet
                ),
                ShortcutTarget::Unresolved
            );
        });
    }

    /// 読み取り自体が失敗する（未ログイン・API エラー）ときも `Unresolved` で無反応にしない。
    #[test]
    fn falls_back_when_remote_link_file_cannot_be_read() {
        with_com(|| {
            let remote = "https://contoso.sharepoint.com/sites/T/Docs/x.lnk";
            let fs = Arc::new(MockFileSystem::new(vec![remote]));
            fs.set_should_fail(true);

            assert_eq!(
                NativeShortcutResolver.resolve_remote(
                    fs.as_ref(),
                    Path::new(remote),
                    LinkKind::Shell
                ),
                ShortcutTarget::Unresolved
            );
        });
    }

    /// `.lnk` として読めない中身（別形式のファイル）は `Unresolved`（＝従来経路 ＝ ブラウザ）。
    #[test]
    fn falls_back_when_remote_bytes_are_not_a_shortcut() {
        with_com(|| {
            let remote = "https://contoso.sharepoint.com/sites/T/Docs/fake.lnk";
            let fs = remote_fs_serving(remote, b"not a shortcut".to_vec());

            assert_eq!(
                NativeShortcutResolver.resolve_remote(
                    fs.as_ref(),
                    Path::new(remote),
                    LinkKind::Shell
                ),
                ShortcutTarget::Unresolved
            );
        });
    }

    /// `.lnk` でないファイルや存在しないパスは `Unresolved`（＝従来経路へフォールバック）。
    #[test]
    fn resolves_non_shortcut_as_unresolved() {
        let dir = tempfile::tempdir().unwrap();
        let not_lnk = dir.path().join("plain.txt");
        std::fs::write(&not_lnk, b"not a shortcut").unwrap();

        with_com(|| {
            assert_eq!(resolve_shortcut(&not_lnk), ShortcutTarget::Unresolved);
            assert_eq!(
                resolve_shortcut(&dir.path().join("missing.lnk")),
                ShortcutTarget::Unresolved
            );
        });
    }
}
