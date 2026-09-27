//! 場所ごとの設定を引くための照合キー（#2302）。
//!
//! タブの装飾（#1437）・フォルダー別ビュー（`folder_views`, #478）・カーソル位置の記憶（#1405）は、
//! 場所を [`VirtualPath::to_canonical_url`] の文字列で持つ。正規 URL は綴りを保つ（保存・表示の
//! ため）が、ローカルのパスは大文字小文字を区別しないので、**照合**は綴りの大小を畳んで行う。
//!
//! 開いた経路で綴りが割れる場所は、実表記への補正（#2264 の `real_case_path`）を通っても残る:
//!
//! - UNC のサーバー名・共有名（`real_case_path` は Prefix に触らず、`GetLongPathNameW` も入力の
//!   綴りを返す。実測: `\\LOCALHOST\c$\…` と `\\localhost\C$\…`）。
//! - 書庫の外側パス（アドレスバー・argv・IPC は `from_physical_*_archives` で組み、補正を通らない）。
//! - #2264 より前に入力どおりの綴りで保存されたキーと、手で書いたキー。
//!
//! 入口で綴りを揃える形（案 B）では UNC と保存済みキーが直らないので、照合の側で畳む。

use super::VirtualPath;
use std::path::PathBuf;

/// `url`（`VirtualPath::to_canonical_url()`）の照合キー。2 つの正規 URL が同じ場所を指すなら
/// 同じキーになる。**キーは比較にだけ使い、保存・表示には使わない**（綴りが崩れる）。
///
/// - ローカル（`Physical`）はパス全体の大小を畳む。UNC のサーバー名・共有名も含む。
/// - 書庫（`Archive`）は外側の物理パスだけ畳み、書庫内のパスはそのまま（書庫の中の名前は
///   大小を区別する）。
/// - それ以外（クラウド・接続型・`shell://`・検索など）は区別する FS なので `url` をそのまま返す。
/// - WSL（`\\wsl.localhost\<distro>\…`）は中身が Linux の FS で大小を区別するので畳まない。
/// - `://` を含む疑似ルート（`onedrive-root://` 等）も畳まない。
pub fn location_match_key(url: &str) -> String {
    match fold_location(&VirtualPath::from_string(url)) {
        Some(folded) => folded.to_canonical_url(),
        None => url.to_string(),
    }
}

/// 2 つの正規 URL が同じ場所を指すか（[`location_match_key`] が一致するか）。
pub fn same_location(left: &str, right: &str) -> bool {
    left == right || location_match_key(left) == location_match_key(right)
}

/// 大小を畳んだ `VirtualPath`。畳む対象でなければ `None`。
fn fold_location(path: &VirtualPath) -> Option<VirtualPath> {
    match path {
        VirtualPath::Physical(p) => {
            let s = p.to_string_lossy();
            if s.contains("://") || is_under_wsl(&s) {
                return None;
            }
            Some(VirtualPath::Physical(PathBuf::from(fold_case(&s))))
        }
        VirtualPath::Archive {
            archive_path,
            internal_path,
        } => Some(VirtualPath::Archive {
            archive_path: Box::new(fold_location(archive_path)?),
            internal_path: internal_path.clone(),
        }),
        _ => None,
    }
}

/// `path` が WSL の共有（ルートとその配下）か。[`super::wsl_distro_name`] は共有ルート
/// **ちょうど**しか答えないので、接頭辞だけを同じ規則（大小無視）で見る。
fn is_under_wsl(path: &str) -> bool {
    [super::WSL_UNC_PREFIX, super::WSL_UNC_PREFIX_LEGACY]
        .iter()
        .any(|prefix| {
            path.get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        })
}

/// 1 文字ずつ大文字へ写す。写像が 1 文字にならない文字（`ß` → `SS` 等）はそのまま残す——
/// NTFS の大小の同一視（upcase テーブル）は 1 文字対 1 文字なので、展開すると別の名前と重なる。
fn fold_case(s: &str) -> String {
    s.chars()
        .map(|c| {
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(u), None) => u,
                _ => c,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn physical_url(path: &str) -> String {
        VirtualPath::Physical(PathBuf::from(path)).to_canonical_url()
    }

    /// ローカルのパスは大小の綴り違い（非 ASCII を含む）を同じ場所として扱う。
    /// 正規 URL は非 ASCII をパーセントエンコードするので、URL 文字列のまま ASCII だけ畳む
    /// 実装では `Ä` と `ä` が別のキーになる。
    #[test]
    fn location_match_key_folds_physical_case() {
        assert_eq!(
            location_match_key(&physical_url(r"C:\Work\Ärchiv")),
            location_match_key(&physical_url(r"C:\work\ärchiv")),
        );
        // UNC のサーバー名・共有名（`real_case_path` が直さない部分）も畳む。
        assert!(same_location(
            &physical_url(r"\\LOCALHOST\c$\Windows"),
            &physical_url(r"\\localhost\C$\windows"),
        ));
        // 書庫の外側パス（補正を通らない。ドライブ文字も小文字のまま残る）。
        let upper =
            VirtualPath::from_archive(PathBuf::from(r"C:\Data\A.zip"), PathBuf::from("dir"));
        let lower =
            VirtualPath::from_archive(PathBuf::from(r"c:\data\a.ZIP"), PathBuf::from("dir"));
        assert!(same_location(
            &upper.to_canonical_url(),
            &lower.to_canonical_url()
        ));
        // 別の場所は別のまま。
        assert!(!same_location(
            &physical_url(r"C:\Work\a"),
            &physical_url(r"C:\Work\b"),
        ));
    }

    /// 大小を区別する場所は畳まない。
    #[test]
    fn location_match_key_keeps_case_sensitive_schemes() {
        for (left, right) in [
            ("gdrive://Folder", "gdrive://folder"),
            (
                "sftp://alice@example.com:22/Home",
                "sftp://alice@example.com:22/home",
            ),
        ] {
            assert!(!same_location(left, right), "{left} と {right}");
        }
        // 書庫内のパスは区別する（外側だけ畳む）。
        let a = VirtualPath::from_archive(PathBuf::from(r"C:\a.zip"), PathBuf::from("Dir"));
        let b = VirtualPath::from_archive(PathBuf::from(r"C:\a.zip"), PathBuf::from("dir"));
        assert!(!same_location(&a.to_canonical_url(), &b.to_canonical_url()));
        // WSL の中身は Linux の FS。
        assert!(!same_location(
            &physical_url(r"\\wsl.localhost\Ubuntu\home\A"),
            &physical_url(r"\\wsl.localhost\Ubuntu\home\a"),
        ));
        assert!(!same_location(
            &physical_url(r"\\wsl$\Ubuntu\home\A"),
            &physical_url(r"\\wsl$\Ubuntu\home\a"),
        ));
    }

    /// `ß` のように大文字化で文字数が増える文字は畳まない（`SS` と重ねない）。
    #[test]
    fn fold_case_does_not_expand() {
        assert_ne!(
            location_match_key(&physical_url(r"C:\straße")),
            location_match_key(&physical_url(r"C:\STRASSE")),
        );
    }
}
