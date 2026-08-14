//! インターネットショートカット（`.url`）の読み取り（#1055）。
//!
//! `.url` は INI 形式のテキストファイルなので、`IUniformResourceLocatorW`（COM）を使わず
//! 素直に読んで解釈する。解釈そのものは
//! [`crate::domain::internet_shortcut`] にある純粋関数で、ここが担うのは
//! **ファイルからバイト列を読むところだけ**。
//!
//! 読み取りは応答しないネットワーク共有でブロックしうるため、`.lnk` と同じく背景ジョブから
//! 呼ぶこと（`ShortcutResolveJob`）。

use crate::domain::internet_shortcut::{
    cloud_location_for_url, is_browser_openable_url, parse_internet_shortcut,
};
use crate::domain::shortcut::ShortcutTarget;
use std::path::Path;

/// `.url` の中身に許す最大バイト数。
///
/// 実物は数百バイト。上限を設けるのは、拡張子だけ `.url` の巨大ファイルを掴まされたときに
/// ワーカースレッドで丸ごと読み込まないため（読めなければ `Unresolved` ＝従来経路へ落ちる）。
const MAX_URL_FILE_BYTES: u64 = 64 * 1024;

/// `.url` のリンク先を解決する（#1055）。
///
/// NextFiler でブラウズできるクラウドを指していれば [`ShortcutTarget::Location`]、それ以外
/// （一般 Web URL / 構文でファイルと判る共有リンク / `URL=` を欠く・壊れた `.url` / 読めない）は
/// [`ShortcutTarget::Unresolved`] を返し、呼び出し側は従来どおり `.url` 自体をシェルへ委譲する
/// （＝既定ブラウザーが開く）。
///
/// **`Location` は「候補」であって、フォルダーだと確定したわけではない。** 正規 URL が
/// フォルダーかファイルかは URL の構文からは決められないため、確定は
/// [`ShortcutResolveJob`](crate::application::job_manager::ShortcutResolveJob) が
/// リンク先の FS へ `get_item()` を投げて行う（ここは FS を持たない）。
///
/// `.lnk` と違い [`ShortcutTarget::Broken`] は返さない。リンク切れかどうかもリンク先の FS しか
/// 知らず、到達できないリンクはジョブ側で `Unresolved` へ落ちてブラウザーで開かれる。
pub fn resolve_internet_shortcut(url_path: &Path) -> ShortcutTarget {
    let Some(content) = read_shortcut_text(url_path) else {
        return ShortcutTarget::Unresolved;
    };
    parse_internet_shortcut(&content)
        .as_deref()
        .and_then(cloud_location_for_url)
        .map_or(ShortcutTarget::Unresolved, ShortcutTarget::Location)
}

/// リモート FS 上の `.url`（一時ファイルへ落としたもの）のリンク先を解決する（#1062）。
///
/// ローカル版との違いは**一般 Web URL の扱い**だけ。ローカルでは `Unresolved` を返して `.url`
/// 自体をシェルへ委ねれば埋め込み URL がブラウザーで開くが、リモートでは `.url` 自体をシェルへ
/// 渡せないため、同じことをすると従来経路が開くのは**リンクファイルその物**（クラウドなら
/// その `browser_url()`、アーカイブなら「開く先が無い」トースト）になり、リンク先へ到達
/// できない。そこで解析した URL を [`ShortcutTarget::WebUrl`] として呼び出し側まで運ぶ。
///
/// ブラウザーへ直接渡すのは `http` / `https` に限る（[`is_browser_openable_url`]）。それ以外は
/// [`ShortcutTarget::Unresolved`] で従来経路へ落とす。
pub fn resolve_remote_internet_shortcut(url_path: &Path) -> ShortcutTarget {
    let Some(content) = read_shortcut_text(url_path) else {
        return ShortcutTarget::Unresolved;
    };
    let Some(url) = parse_internet_shortcut(&content) else {
        return ShortcutTarget::Unresolved;
    };
    if let Some(location) = cloud_location_for_url(&url) {
        return ShortcutTarget::Location(location);
    }
    if is_browser_openable_url(&url) {
        return ShortcutTarget::WebUrl(url);
    }
    log::debug!("remote `.url` target is not browser-openable: {url}");
    ShortcutTarget::Unresolved
}

/// `.url` をテキストとして読む。読めない／大きすぎる場合は `None`。
///
/// エンコードは UTF-8 とみなして lossy 変換する（`.url` の URL 部分は実質 ASCII）。BOM は
/// 解釈側（`parse_internet_shortcut`）が落とす。
fn read_shortcut_text(url_path: &Path) -> Option<String> {
    let too_large = std::fs::metadata(url_path)
        .map(|meta| meta.len() > MAX_URL_FILE_BYTES)
        .unwrap_or(true);
    if too_large {
        return None;
    }
    let bytes = std::fs::read(url_path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::VirtualPath;

    /// `.url` を書き出してパスを返す。
    fn write_url_file(dir: &Path, name: &str, content: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, content).unwrap();
        path
    }

    /// SharePoint のフォルダー URL を持つ `.url` は遷移先として解決される。
    #[test]
    fn resolves_sharepoint_folder_url_to_location() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_url_file(
            dir.path(),
            "team.url",
            "[InternetShortcut]\r\nURL=https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports\r\n",
        );

        match resolve_internet_shortcut(&path) {
            ShortcutTarget::Location(VirtualPath::SharePoint { url }) => {
                assert!(url.contains("/sites/Team/"), "解決した URL: {url}");
            }
            other => panic!("クラウドの場所として解決されるべき: {other:?}"),
        }
    }

    /// 一般 Web URL の `.url` は従来経路（＝ブラウザー）へ落とす。
    #[test]
    fn resolves_generic_web_url_as_unresolved() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_url_file(
            dir.path(),
            "web.url",
            "[InternetShortcut]\r\nURL=https://example.com/\r\n",
        );
        assert_eq!(resolve_internet_shortcut(&path), ShortcutTarget::Unresolved);
    }

    /// `URL=` を欠く／壊れた `.url`、存在しないパスも従来経路へ落とす（無反応にしない）。
    #[test]
    fn resolves_broken_url_file_as_unresolved() {
        let dir = tempfile::tempdir().unwrap();
        let no_key = write_url_file(
            dir.path(),
            "no_key.url",
            "[InternetShortcut]\r\nIconIndex=0\r\n",
        );
        assert_eq!(
            resolve_internet_shortcut(&no_key),
            ShortcutTarget::Unresolved
        );

        let garbage = write_url_file(dir.path(), "garbage.url", "\u{0}\u{1}\u{2}not an ini");
        assert_eq!(
            resolve_internet_shortcut(&garbage),
            ShortcutTarget::Unresolved
        );

        assert_eq!(
            resolve_internet_shortcut(&dir.path().join("missing.url")),
            ShortcutTarget::Unresolved
        );
    }

    /// 拡張子だけ `.url` の巨大ファイルは読み込まずに従来経路へ落とす。
    #[test]
    fn skips_oversized_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut content =
            String::from("[InternetShortcut]\r\nURL=https://www.dropbox.com/home/Projects\r\n");
        content.push_str(&"x".repeat(MAX_URL_FILE_BYTES as usize + 1));
        let path = write_url_file(dir.path(), "huge.url", &content);

        assert_eq!(resolve_internet_shortcut(&path), ShortcutTarget::Unresolved);
    }
}
