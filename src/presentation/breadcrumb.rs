//! パンくずセグメントの生成（#676）。
//!
//! `VirtualPath` を「クリックできる階層セグメントの列」へ落とす。祖先の並び自体は
//! ツリービューと共有する [`ancestor_chain`] が決め、ここはそれに**表示ラベルを与える**
//! 役割に徹する。
//!
//! 層配置: ラベルのローカライズ（`section_display_name` → Fluent i18n）が要るため
//! presentation 層に置く。domain の [`VirtualPath::address_bar_path`] は i18n を引けず
//! セクション名が英語固定になるため、単独では使わない。

use crate::application::navigator::ancestor_chain;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::utils::section_display_name;

/// パンくずの 1 セグメント。
#[derive(Debug, Clone, PartialEq)]
pub struct BreadcrumbSegment {
    /// 表示ラベル（ローカライズ済み）。
    pub label: String,
    /// クリック時の移動先。
    pub target: VirtualPath,
}

/// セグメント 1 つの表示ラベルを決める。
///
/// 決定順は「セクション見出しの固定ローカライズ名 → 疑似ルートのフレンドリ名 →
/// `file_name()` → `address_bar_path()`」。
///
/// `file_name()` を単独で使えない理由が 2 つある。ドライブ直下（`C:\`）は
/// `PathBuf::file_name()` が `None` を返し、疑似ルート（`onedrive-root://` 等）は
/// `"onedrive-root:"` のような内部表現が漏れる。どちらも `address_bar_path()` 側が
/// フレンドリ名を持っている。
pub fn segment_label(segment: &VirtualPath) -> String {
    // セクション見出し（pinned:// / drives:// / cloud://）とホームはレジストリの
    // ローカライズ名を単一ソースとする（#664）。
    if let Some(name) = section_display_name(segment) {
        return name;
    }

    if let VirtualPath::Physical(p) = segment
        && p.to_string_lossy().contains("://")
    {
        // 疑似ルート（sharepoint-root:// / sharepoint-site://{url} / onedrive-root://）。
        // address_bar_path がブランド名／サイト名へ整形する（display.rs）。
        return segment.address_bar_path();
    }

    segment
        .file_name()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| segment.address_bar_path())
}

/// `current` のパンくずセグメント列を、**最上位の祖先が先頭・`current` 自身が末尾**で返す。
///
/// 戻り値は必ず 1 要素以上（最低でも `current` 自身）を含む。
pub fn build_segments(current: &VirtualPath) -> Vec<BreadcrumbSegment> {
    ancestor_chain(current)
        .into_iter()
        .map(|target| BreadcrumbSegment {
            label: segment_label(&target),
            target,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WSL は「WSL > Ubuntu > home」と出す（#658）。共有ルートは `Path::file_name()` が
    /// `None` なので、フレンドリ名が無いと末尾が `\\wsl.localhost\Ubuntu` の生表示に落ちる。
    #[test]
    fn wsl_segments_use_distribution_name() {
        let path = VirtualPath::from_string(r"\\wsl.localhost\Ubuntu\home");
        let labels: Vec<String> = build_segments(&path).into_iter().map(|s| s.label).collect();
        // fl! はテスト環境ではキー文字列を返す（i18n 未ロード）。
        assert_eq!(labels, vec!["tree-section-wsl", "Ubuntu", "home"]);
    }

    #[test]
    fn local_path_segments_are_clickable_ancestors() {
        let path = VirtualPath::from_string(r"C:\Users\test\Documents");
        let segments = build_segments(&path);

        // drives:// > C:\ > Users > test > Documents
        assert_eq!(segments.len(), 5);
        assert_eq!(segments.last().unwrap().label, "Documents");
        assert_eq!(segments.last().unwrap().target, path);
        // 中間セグメントはフォルダー名のみ（フルパスではない）
        assert_eq!(segments[2].label, "Users");
        assert_eq!(
            segments[2].target,
            VirtualPath::from_string(r"C:\Users"),
            "中間セグメントのクリック先はその階層そのもの"
        );
    }

    #[test]
    fn drive_root_falls_back_to_address_bar_path() {
        // C:\ は file_name() が None を返すため、address_bar_path へフォールバックする
        let segments = build_segments(&VirtualPath::from_string(r"C:\"));
        let drive = segments.last().unwrap();
        assert_eq!(drive.label, r"C:\");
        assert!(!drive.label.is_empty());
    }

    #[test]
    fn section_root_label_uses_localized_registry_name() {
        // セクション見出しは address_bar_path の英語固定値ではなくレジストリ名を使う
        let path = VirtualPath::from_string("drives://");
        let segments = build_segments(&path);

        assert_eq!(segments.len(), 1);
        assert_eq!(
            segments[0].label,
            section_display_name(&path).expect("セクション名が引けること")
        );
    }

    #[test]
    fn google_drive_segments_show_display_names_not_file_ids() {
        let root = VirtualPath::from_string("gdrive://root");
        let child = root
            .id_based_child("gdrive://abc123", "作業フォルダー")
            .expect("gdrive child");

        let segments = build_segments(&child);
        let last = segments.last().unwrap();

        assert_eq!(last.label, "作業フォルダー", "file_id ではなく表示名を出す");
        assert!(
            !last.label.contains("abc123"),
            "file_id が表示に漏れている: {}",
            last.label
        );
        assert_eq!(last.target, child);
    }

    #[test]
    fn box_segments_show_display_names_not_file_ids() {
        let root = VirtualPath::from_string("box://0");
        let child = root.id_based_child("box://999", "案件").expect("box child");

        let last = build_segments(&child).last().unwrap().clone();
        assert_eq!(last.label, "案件");
        assert!(!last.label.contains("999"));
    }

    #[test]
    fn pseudo_cloud_roots_use_friendly_names() {
        // onedrive-root:// が "onedrive-root:" のような内部表現で漏れないこと
        let path = VirtualPath::from_string(
            crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH,
        );
        let segments = build_segments(&path);
        let last = segments.last().unwrap();

        assert_eq!(last.label, "OneDrive");
        assert!(!last.label.contains("://"));
        assert!(!last.label.contains("onedrive-root"));
    }

    #[test]
    fn every_segment_has_a_non_empty_label() {
        // どのスキームでも空ラベル（クリックできない不可視セグメント）を作らない
        let cases = [
            VirtualPath::from_string(r"C:\Users\test"),
            VirtualPath::from_string("drives://"),
            VirtualPath::from_string("cloud://"),
            VirtualPath::from_string("pinned://"),
            VirtualPath::from_string("gdrive://root"),
            VirtualPath::from_string("box://0"),
        ];

        for case in cases {
            for segment in build_segments(&case) {
                assert!(
                    !segment.label.trim().is_empty(),
                    "空ラベルのセグメント: case={case:?}"
                );
            }
        }
    }
}
