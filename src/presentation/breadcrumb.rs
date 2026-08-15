//! パンくずセグメントの生成（#676）とシェブロンフライアウトの項目生成（#825）。
//!
//! `VirtualPath` を「クリックできる階層セグメントの列」へ落とす。祖先の並び自体は
//! ツリービューと共有する [`ancestor_chain`] が決め、ここはそれに**表示ラベルを与える**
//! 役割に徹する。
//!
//! 層配置: ラベルのローカライズ（`section_display_name` → Fluent i18n）が要るため
//! presentation 層に置く。domain の [`VirtualPath::address_bar_path`] は i18n を引けず
//! セクション名が英語固定になるため、単独では使わない。

use crate::application::navigator::ancestor_chain;
use crate::domain::file_system::FileItem;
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

/// フライアウトに並べる項目数の上限（#825）。
///
/// `TrackPopupMenu` は数千項目でもスクロール矢印付きで開くが、生成（項目ごとの
/// `AppendMenuW` + アイコンビットマップ）と描画の代償が線形に伸び、目で追える量も超える。
/// 超過分は黙って落とさず、無効項目で残り件数を示す（[`FlyoutChildren::dropped`]）。
pub const FLYOUT_ITEM_LIMIT: usize = 100;

/// フライアウトの 1 項目。
#[derive(Debug, Clone, PartialEq)]
pub struct FlyoutEntry {
    /// メニューに出す表示名。
    pub label: String,
    /// 選択時の移動先。
    pub target: VirtualPath,
}

/// [`flyout_children`] の結果。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FlyoutChildren {
    /// 並べる項目（上限まで）。
    pub entries: Vec<FlyoutEntry>,
    /// 上限で並べなかった件数。0 なら全件出している。
    pub dropped: usize,
}

/// 子フォルダーの列挙結果（`dirs`）を、`parent` 配下のフライアウト項目へ落とす。
///
/// 子の `VirtualPath` は **`id_based_child` → `from_string` フォールバック**の順で組む
/// （`tree_controller::handle_tree_expansion_complete` と同じ規約）。Google Drive / Box の
/// 子 `FileItem` は `path` に file_id しか持たないため、`from_string` だけで組むと
/// セグメントの表示名が落ちてパンくずが file_id を晒す。
///
/// `.` / `..` は落とす。FS の列挙はこれらを**含んだまま**返し（一覧ペインは `..` で上へ戻る
/// 導線に使う）、除外は受け取り側の責務になっている——ツリーの
/// `handle_tree_expansion_complete` も同じ位置で落としている。ここを忘れると「サブフォルダーの
/// 一覧」に親へ戻る項目が混ざる（実機で確認）。
///
/// `dirs` の並びは呼び出し元（列挙ジョブ）が決めた順をそのまま保つ。
pub fn flyout_children(parent: &VirtualPath, dirs: &[FileItem], limit: usize) -> FlyoutChildren {
    let listed: Vec<&FileItem> = dirs
        .iter()
        .filter(|dir| dir.name != "." && dir.name != "..")
        .collect();
    let entries: Vec<FlyoutEntry> = listed
        .iter()
        .take(limit)
        .map(|dir| {
            let raw = dir.path.to_string_lossy();
            let target = parent
                .id_based_child(&raw, &dir.name)
                .unwrap_or_else(|| VirtualPath::from_string(&raw));
            // 表示名は列挙が付けた名前を第一にする（ドライブの "C:\" や pinned の別名など、
            // パスからは復元できない名前がある）。空のときだけセグメント規則へ落とす。
            let label = if dir.name.trim().is_empty() {
                segment_label(&target)
            } else {
                dir.name.clone()
            };
            FlyoutEntry { label, target }
        })
        .collect();
    FlyoutChildren {
        // 落とした件数は「上限で並べなかった数」だけを数える（`.` / `..` は元から項目ではない）。
        dropped: listed.len().saturating_sub(entries.len()),
        entries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WSL は「WSL > Ubuntu > home」と出す（#658）。共有ルートは `Path::file_name()` が
    /// `None` なので、フレンドリ名が無いと末尾が `\\wsl.localhost\Ubuntu` の生表示に落ちる。
    ///
    /// 先頭のセクション名は**キー文字列で書かない**（#1663）。`i18n::LOADER` はプロセス全体で
    /// 1 つなので、同じテストバイナリの中で `i18n::init` を呼ぶテストが先に走ると `fl!` は
    /// 訳文（`WSL`）を返す。キーを期待値に直書きするとテスト順で稀に落ちるので、解決結果か
    /// どうかは [`i18n::resolved_like`] で見る（期待値を産出の前後 2 回引くので、初期化の
    /// 瞬間を跨いでも成立する）。末尾 2 つは i18n を通らないのでそのまま比べる。
    #[test]
    fn wsl_segments_use_distribution_name() {
        let path = VirtualPath::from_string(r"\\wsl.localhost\Ubuntu\home");
        crate::infrastructure::i18n::resolved_like("tree-section-wsl", || {
            let segments = build_segments(&path);
            let labels: Vec<&str> = segments.iter().map(|s| s.label.as_str()).collect();
            assert_eq!(labels.len(), 3, "WSL > Ubuntu > home: {labels:?}");
            assert_eq!(labels[1..], ["Ubuntu", "home"]);
            segments[0].label.clone()
        })
        .expect("先頭は WSL セクションのローカライズ名");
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

    // ===== シェブロンフライアウトの項目生成（#825）=====

    use crate::domain::file_system::FileType;
    use std::path::PathBuf;

    fn dir(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    #[test]
    fn flyout_children_build_clickable_local_targets() {
        let parent = VirtualPath::from_string(r"C:\Users");
        let dirs = [
            dir("test", r"C:\Users\test"),
            dir("Public", r"C:\Users\Public"),
        ];
        let children = flyout_children(&parent, &dirs, FLYOUT_ITEM_LIMIT);

        assert_eq!(children.dropped, 0);
        // 並びは列挙が決めた順のまま（ジョブが名前順に整えている）。
        assert_eq!(
            children
                .entries
                .iter()
                .map(|e| e.label.as_str())
                .collect::<Vec<_>>(),
            vec!["test", "Public"]
        );
        assert_eq!(
            children.entries[0].target,
            VirtualPath::from_string(r"C:\Users\test")
        );
    }

    #[test]
    fn flyout_children_of_google_drive_keep_display_names() {
        // GD/Box の子 FileItem は path に file_id しか持たない。`from_string` だけで組むと
        // 移動先セグメントの表示名が落ち、移動した先のパンくずが file_id を晒す。
        let parent = VirtualPath::from_string("gdrive://root");
        let dirs = [dir("作業フォルダー", "gdrive://abc123")];
        let children = flyout_children(&parent, &dirs, FLYOUT_ITEM_LIMIT);

        let entry = &children.entries[0];
        assert_eq!(entry.label, "作業フォルダー");
        assert_eq!(
            entry.target,
            parent
                .id_based_child("gdrive://abc123", "作業フォルダー")
                .expect("gdrive child")
        );
        // 移動先から作り直したパンくずでも file_id が出ない。
        let last = build_segments(&entry.target).last().unwrap().clone();
        assert_eq!(last.label, "作業フォルダー");
        assert!(!last.label.contains("abc123"));
    }

    #[test]
    fn flyout_children_of_box_keep_display_names() {
        let parent = VirtualPath::from_string("box://0");
        let dirs = [dir("案件", "box://999")];
        let children = flyout_children(&parent, &dirs, FLYOUT_ITEM_LIMIT);

        assert_eq!(children.entries[0].label, "案件");
        assert_eq!(
            children.entries[0].target,
            parent
                .id_based_child("box://999", "案件")
                .expect("box child")
        );
    }

    #[test]
    fn flyout_children_report_what_the_cap_dropped() {
        // 上限で切った分を黙って落とすと「全部出ている」と誤読される。件数を返して
        // 呼び出し側が無効項目で示す。
        let parent = VirtualPath::from_string(r"C:\many");
        let dirs: Vec<FileItem> = (0..10)
            .map(|i| dir(&format!("d{i}"), &format!(r"C:\many\d{i}")))
            .collect();
        let children = flyout_children(&parent, &dirs, 4);

        assert_eq!(children.entries.len(), 4);
        assert_eq!(children.dropped, 6);
        assert_eq!(children.entries.last().unwrap().label, "d3");
    }

    #[test]
    fn flyout_children_drop_the_dot_entries() {
        // FS の列挙は `..` を含んだまま返す（一覧ペインが上へ戻る導線に使う）。落とし忘れると
        // 「サブフォルダーの一覧」に親へ戻る項目が混ざる（実機で確認した欠陥）。
        let parent = VirtualPath::from_string(r"C:\Windows\System32");
        let dirs = [
            dir("..", r"C:\Windows"),
            dir(".", r"C:\Windows\System32"),
            dir("drivers", r"C:\Windows\System32\drivers"),
        ];
        let children = flyout_children(&parent, &dirs, FLYOUT_ITEM_LIMIT);

        assert_eq!(
            children
                .entries
                .iter()
                .map(|e| e.label.as_str())
                .collect::<Vec<_>>(),
            vec!["drivers"]
        );
        // 元から項目でないものを「上限で落とした件数」に数えない。
        assert_eq!(children.dropped, 0);
    }

    #[test]
    fn the_cap_counts_only_real_children() {
        // `..` が上限の枠を食ったり、残り件数の表示を狂わせたりしないこと。
        let parent = VirtualPath::from_string(r"C:\many");
        let mut dirs = vec![dir("..", r"C:\")];
        dirs.extend((0..5).map(|i| dir(&format!("d{i}"), &format!(r"C:\many\d{i}"))));
        let children = flyout_children(&parent, &dirs, 2);

        assert_eq!(
            children
                .entries
                .iter()
                .map(|e| e.label.as_str())
                .collect::<Vec<_>>(),
            vec!["d0", "d1"]
        );
        assert_eq!(children.dropped, 3);
    }

    #[test]
    fn flyout_children_of_an_empty_folder_are_empty_not_a_placeholder() {
        // 「サブフォルダーがありません」は表示側の文言。ここは 0 件をそのまま返す。
        let children = flyout_children(
            &VirtualPath::from_string(r"C:\leaf"),
            &[],
            FLYOUT_ITEM_LIMIT,
        );
        assert!(children.entries.is_empty());
        assert_eq!(children.dropped, 0);
    }

    #[test]
    fn a_nameless_child_falls_back_to_the_segment_label() {
        // 疑似 FS が名前を持たない項目を返しても、空ラベル（押せるのに見えない項目）は作らない。
        let parent = VirtualPath::from_string("drives://");
        let children = flyout_children(&parent, &[dir("  ", r"C:\")], FLYOUT_ITEM_LIMIT);
        assert_eq!(children.entries[0].label, r"C:\");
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
