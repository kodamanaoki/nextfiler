//! 一覧の 1 項目を、保存・照合に使える**正規 URL**へ直す（#657 / #1317）。
//!
//! ピン留め（#657）とファイルタグ（#1317）は、どちらも「一覧で選んだ項目」を
//! `VirtualPath::to_canonical_url()` の文字列で覚える。導出をそれぞれの入口で書くと、
//! 下に並ぶ例外のどれかを片方だけ取りこぼす——**取りこぼしは入口の数だけ再発する**ので、
//! 導出はこの 1 関数に閉じる。
//!
//! 素朴に `current.join(&item.name)` としてよいのは、カレントが実体を持つ普通のフォルダーの
//! ときだけで、次の 3 種は別扱いが要る:
//!
//! - **合成一覧**（`pinned://` / `search://`）: 項目は別の場所の実体を指しており、
//!   `item.path` 自体が完全なロケーション。`join` すると `"pinned://\名前"` のような
//!   どこも指さない文字列になる。
//! - **フラット ID のクラウド**（Google Drive / Box）: 項目のアドレスは表示名ではなく
//!   不透明 ID。`join(&item.name)` は表示名を ID の位置へ連結してしまい、API は 404 を返す
//!   （#774 と同じ罠）。ID から child を組む＝ダブルクリックのナビゲーションと同じ規則。
//! - **セクション見出し**（`drives://` / `cloud://` / `wsl://` / `home://`）: 配下の項目は
//!   `join` で導出できない合成ノード。対象外（`None`）とし、判定はスキームレジストリへ
//!   委ねるのでセクションが増えてもここは変わらない（#658 で `wsl://` を個別列挙から
//!   取りこぼした）。

use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::VirtualPath;

/// カレント `current` を表示中の一覧にある `item` の正規 URL。導出できない場所なら `None`。
///
/// `item` の種別（ファイル／ディレクトリ）は問わない。ディレクトリだけを対象にしたい
/// 呼び出し側（ピン留め）は、呼ぶ前に自分で絞る。
pub fn item_canonical_url(current: &VirtualPath, item: &FileItem) -> Option<String> {
    // 合成一覧の項目は、それ自身が完全なロケーション。
    if is_synthetic_listing(current) {
        return Some(VirtualPath::from_string(&item.path.to_string_lossy()).to_canonical_url());
    }
    if current.is_shell() || is_section_listing(current) {
        return None;
    }
    let child = match current {
        VirtualPath::GoogleDrive { .. } => flat_id_child(current, item, "gdrive://"),
        VirtualPath::Box { .. } => flat_id_child(current, item, "box://"),
        _ => current.join(&item.name),
    };
    Some(child.to_canonical_url())
}

/// 項目が「別の場所の実体」を指す合成一覧か（`pinned://` / 検索結果）。
///
/// 横断集約ビュー（`tag://`, #1318）を足すときは**ここへ 1 つ足す**。足し忘れると、集約ビュー
/// 上で付けたタグが `join` 由来のゴミキーへ入り、元の場所では付いていないように見える。
fn is_synthetic_listing(current: &VirtualPath) -> bool {
    if matches!(current, VirtualPath::Search { .. }) {
        return true;
    }
    matches!(current, VirtualPath::Physical(p)
        if p.to_string_lossy() == crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH)
}

/// カレントがセクション見出し（`drives://` 等）か。判定はスキームレジストリの単一ソースへ委ねる。
fn is_section_listing(current: &VirtualPath) -> bool {
    matches!(current, VirtualPath::Physical(p)
        if super::is_section_root(&p.to_string_lossy()))
}

/// フラット ID のクラウド（Google Drive / Box）で、`item.path` の ID から子パスを組む。
///
/// child を組めない（カレントがそのサービスのパスでない等）ときは `item.path` をそのまま
/// 解釈する。表示名セグメントは落ちるが、ID は保たれるので指す先は変わらない。
fn flat_id_child(current: &VirtualPath, item: &FileItem, scheme: &str) -> VirtualPath {
    let raw = item.path.to_string_lossy();
    let file_id = raw.strip_prefix(scheme).unwrap_or(&raw);
    let child = if scheme == "gdrive://" {
        current.google_drive_child(file_id, &item.name)
    } else {
        current.box_child(file_id, &item.name)
    };
    child.unwrap_or_else(|| VirtualPath::from_string(&raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;
    use std::path::PathBuf;

    fn item(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::File,
            0,
            None,
            0,
        )
    }

    fn physical(p: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(p))
    }

    #[test]
    fn a_normal_folder_joins_the_name() {
        let url = item_canonical_url(&physical(r"C:\work"), &item("a.txt", r"C:\work\a.txt"))
            .expect("普通のフォルダーは導出できる");
        assert_eq!(url, physical(r"C:\work\a.txt").to_canonical_url());
    }

    /// 合成一覧では `item.path` が完全なロケーション。`join` すると
    /// `"pinned://\名前"` のようなどこも指さない文字列になる。
    #[test]
    fn synthetic_listings_use_the_item_path() {
        let pinned = physical("pinned://");
        let url = item_canonical_url(&pinned, &item("work", r"C:\work")).expect("ピン一覧");
        assert_eq!(url, physical(r"C:\work").to_canonical_url());
        assert!(!url.contains("pinned"));
    }

    /// 検索結果の項目も実体を指す。ここを落とすと、検索結果の上で付けたタグが元の場所で
    /// 付いていないように見える。
    #[test]
    fn search_results_use_the_item_path() {
        let search = VirtualPath::from_string("search://file:///C:/work?q=report");
        assert!(
            matches!(search, VirtualPath::Search { .. }),
            "検索 URL として解釈されること: {search:?}"
        );
        let url = item_canonical_url(&search, &item("a.txt", r"C:\work\sub\a.txt"))
            .expect("検索結果");
        assert_eq!(url, physical(r"C:\work\sub\a.txt").to_canonical_url());
    }

    /// フラット ID のクラウドで `join(&item.name)` を使うと、表示名を ID の位置へ連結して
    /// しまう（API は 404 を返す, #774）。ID から child を組むこと。
    #[test]
    fn flat_id_clouds_address_by_id_not_by_display_name() {
        let current = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        let url = item_canonical_url(&current, &item("報告書.docx", "gdrive://abc123"))
            .expect("Google Drive");
        assert!(url.contains("abc123"), "ID がキーに含まれること: {url}");
        assert!(
            !url.contains("gdrive://root/%E5%A0%B1"),
            "表示名を ID として連結してはならない: {url}"
        );

        let current = VirtualPath::Box {
            segments: vec![("0".into(), "Box".into())],
        };
        let url =
            item_canonical_url(&current, &item("report.docx", "box://99887")).expect("Box");
        assert!(url.contains("99887"), "{url}");
    }

    /// セクション見出しの配下は導出できない。個別列挙ではなくレジストリへ委ねているので、
    /// セクションが増えてもここは変わらない（#658 で `wsl://` を取りこぼした）。
    #[test]
    fn section_headers_yield_nothing() {
        for spec in super::super::section_specs() {
            // ホームとピン留めは別扱い（ピンは合成一覧、ホームは子を持たない）。
            if spec.root_path == "pinned://" {
                continue;
            }
            assert_eq!(
                item_canonical_url(&physical(spec.root_path), &item("x", "x")),
                None,
                "root={}",
                spec.root_path
            );
        }
        assert_eq!(
            item_canonical_url(
                &VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string()),
                &item("x", "x")
            ),
            None
        );
    }
}
