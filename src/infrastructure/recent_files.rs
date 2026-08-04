//! ホーム画面（#681）の「最近のファイル」の供給元。
//!
//! Explorer の「最近使用した項目」と同じソース——シェルの Recent フォルダー
//! （`FOLDERID_Recent` = `%APPDATA%\Microsoft\Windows\Recent`）に OS が並べる `.lnk`——を読む。
//! NextFiler 独自の履歴（[`HistoryManager`](crate::application::history_manager)）は**訪問した
//! フォルダー**の記録で、ファイルは載らない。ファイルの「最近」を独自に持つと、他アプリで
//! 開いたファイルが出てこない別物になるため、OS のものをそのまま見る。
//!
//! # UI スレッドから呼ばないこと
//!
//! `.lnk` の解決（`IShellLinkW::Resolve`）と参照先の `metadata` は、参照先が応答しない
//! ネットワーク共有でブロックしうる（`Path::exists()` が SMB で最大 47 秒待った実測がある,
//! #1198）。呼び出し側は必ず背景スレッドで実行し、結果だけを UI スレッドへ返すこと
//! （ホームビューは `HomeController` の背景ロードから呼ぶ）。
//!
//! COM（アパートメントスレッド）初期化済みのスレッドで呼ぶこと。

use crate::domain::file_system::{FileItem, FileType};
use std::path::PathBuf;
use std::time::SystemTime;
use windows::Win32::UI::Shell::{FOLDERID_Recent, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

/// シェルの Recent フォルダーの実体パス。取得できなければ `None`。
fn recent_folder() -> Option<PathBuf> {
    unsafe {
        let pwstr = SHGetKnownFolderPath(&FOLDERID_Recent, KF_FLAG_DEFAULT, None).ok()?;
        if pwstr.is_null() {
            return None;
        }
        let path = pwstr.to_string().ok()?;
        windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
        if path.is_empty() {
            None
        } else {
            Some(PathBuf::from(path))
        }
    }
}

/// 最近使ったファイルを新しい順に最大 `limit` 件返す（#681）。
///
/// Recent フォルダーの `.lnk` を**ショートカット自身の更新時刻**の新しい順に見て、参照先が
/// 実在する**ファイル**のものだけを拾う。`.lnk` の更新時刻はその項目を最後に開いた時刻で、
/// 参照先ファイル自身の更新時刻ではない（後者で並べると、最後に開いた順にならない）。
///
/// 除外するもの:
///
/// - 参照先がフォルダー — ここはファイルの一覧。フォルダーは「ピン留め」と履歴が受け持つ。
/// - 参照先が消えている `.lnk` — Recent には削除済みファイルのリンクが残り続ける。開けない
///   カードを出しても押せるものが無い。
/// - 解決できない `.lnk`（名前空間項目を指すもの等）。
///
/// `limit` 件そろった時点で打ち切る。Recent フォルダーには数百件たまるので、全件を解決すると
/// 表示しないものまで待つことになる。**ソートは全件に対して先に行う**（打ち切ってから並べると
/// 「ディレクトリ列挙順の先頭 N 件」になり、新しい順にならない）。
pub fn list_recent_files(limit: usize) -> Vec<FileItem> {
    let Some(folder) = recent_folder() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return Vec::new();
    };

    // (最後に開いた時刻, `.lnk` のパス) を集めて新しい順に並べる。
    let mut links: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if crate::domain::shortcut::link_kind_of_path(&path)
                != Some(crate::domain::shortcut::LinkKind::Shell)
            {
                return None;
            }
            let used_at = entry.metadata().ok()?.modified().ok()?;
            Some((used_at, path))
        })
        .collect();
    // 新しい順（降順）。`sort_by_key` は降順を直接書けないのでキーを反転して使う。
    links.sort_by_key(|(used_at, _)| std::cmp::Reverse(*used_at));

    // 未準備メディア・切断済みマップドライブの参照先で「ディスクを挿入してください」ダイアログや
    // 長い待ちが出ないようにする（`drives://` の列挙・容量取得と同じガード）。
    crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
        let mut items = Vec::new();
        for (used_at, link) in links {
            if items.len() >= limit {
                break;
            }
            let Some(target) = crate::infrastructure::shortcut::read_link_target(&link) else {
                continue;
            };
            let Ok(meta) = std::fs::metadata(&target) else {
                continue; // 参照先が消えている（Recent には残り続ける）。
            };
            if meta.is_dir() {
                continue;
            }
            let name = target
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| target.to_string_lossy().to_string());
            items.push(FileItem::new(
                name,
                target,
                FileType::File,
                meta.len(),
                Some(used_at),
                0,
            ));
        }
        items
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `limit` を超えて返さない。Recent フォルダーは数百件たまるので、上限が効かないと
    /// 表示しないカードのために `.lnk` を解決し続けることになる。
    ///
    /// 実行環境の Recent の中身に依存しないよう、**件数の上限だけ**を見る（0 件の環境でも通る）。
    #[test]
    fn respects_the_limit() {
        assert!(list_recent_files(3).len() <= 3);
        assert!(list_recent_files(0).is_empty());
    }

    /// 返るのは常にファイル項目。フォルダーは「ピン留め」と履歴の担当で、ここに混ぜない。
    #[test]
    fn yields_only_files() {
        for item in list_recent_files(5) {
            assert_eq!(item.file_type, FileType::File, "{:?}", item.path);
            assert!(!item.name.is_empty(), "{:?}", item.path);
        }
    }
}
