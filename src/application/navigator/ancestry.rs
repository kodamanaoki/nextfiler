//! 祖先チェーン構築（#676）。
//!
//! ある `VirtualPath` から「最上位の祖先 → … → 自分自身」の並びを組み立てる。
//! ツリービューの自動展開（`sync_tree_with_current_path`）とアドレスバーのパンくず
//! （#676）が**同じ並び**を必要とするため、単一の純粋関数へ集約する。
//!
//! 素朴に [`VirtualPath::parent`] を辿るだけでは不足する。`parent()` はバリアントごとに
//! 打ち切り方が非対称で、SharePoint のライブラリルートと OneDrive のルートは `cloud://`
//! へ繋がらず `None` を返して途切れる（`virtual_path/ops.rs`）。一方 Google Drive / Box /
//! Dropbox は `cloud://` まで繋がる。この断絶を、統合スキームレジストリの
//! [`root_vpath_for_service`] と `cloud://` の明示追加で埋めるのがここでの仕事。
//!
//! 層配置: スキームレジストリ（`scheme_registry`）と疑似ルート定数に依存するため domain に
//! は置けず、レジストリと同じ application 層に置く。

use super::root_vpath_for_service;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
use crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH;
use crate::infrastructure::sharepoint_root_filesystem::{
    SHAREPOINT_ROOT_PATH, SHAREPOINT_SITE_PREFIX,
};
use std::path::PathBuf;

/// `path` が SharePoint / OneDrive の疑似ルート（`Physical` 表現）かどうか。
///
/// これらは実体が `Physical` なので [`VirtualPath::is_cloud`] では true にならない。
/// `cloud://` を祖先に持つべきかの判定でのみ併用する。
fn is_pseudo_cloud_root(path: &VirtualPath) -> bool {
    matches!(path, VirtualPath::Physical(p) if {
        let s = p.to_string_lossy();
        s == SHAREPOINT_ROOT_PATH || s.starts_with(SHAREPOINT_SITE_PREFIX) || s == ONEDRIVE_ROOT_PATH
    })
}

/// `current` の祖先チェーンを **最上位の祖先が先頭・`current` 自身が末尾** の順で返す。
///
/// 戻り値は必ず 1 要素以上（最低でも `current` 自身）を含む。
///
/// - `parent()` を辿れるところは辿る（ドライブ直下 `C:\` の親 `drives://` 等はここで入る）
/// - SharePoint の通常サイト配下では、中間の「サイト」ノードを補う
/// - クラウド配下では自サービスのルート疑似ノードを補う（`parent()` が `None` で
///   途切れるバリアントがあるため。OneDrive personal/business は合成ルートへ畳み込まれる）
/// - クラウド配下では「クラウドドライブ」セクション見出し `cloud://` を最上位として補う
pub fn ancestor_chain(current: &VirtualPath) -> Vec<VirtualPath> {
    let mut chain: Vec<VirtualPath> = vec![current.clone()];

    let mut temp_path = current.clone();
    while let Some(parent) = temp_path.parent() {
        chain.push(parent.clone());
        temp_path = parent;
    }

    // SharePoint は中間の「サイト」ノードを持つため、通常サイト配下のみサイトノードを
    // 親として追加する（クラウド共通のルート追加は下の service_type 駆動へ集約, #780）。
    if matches!(current, VirtualPath::SharePoint { .. }) {
        let url = current.to_canonical_url();
        if let Some((site_url, _, _)) = VirtualPath::parse_sharepoint_url_parts(&url)
            && site_url.contains('/')
        {
            chain.push(VirtualPath::Physical(PathBuf::from(format!(
                "{SHAREPOINT_SITE_PREFIX}{site_url}"
            ))));
        }
    }

    // クラウド配下は自サービスのルート疑似ノードを祖先として追加する。旧・バリアント別
    // 5 連続 if（追記漏れ実績あり #657）を、統合スキームレジストリの root_vpath 単一
    // ルックアップへ集約する（#780）。
    //
    // ただし **`parent()` が既に返した祖先は足さない**。Google Drive / Box / Dropbox は
    // ルートの `parent()` が `cloud://` を返すため上の while で「ルート → cloud://」まで
    // 揃っており、無条件に足すと `cloud > root > cloud > root > child` と階層が丸ごと
    // 重複する。補完が要るのは `parent()` が `None` で途切れる SharePoint ライブラリルート
    // と OneDrive ルートだけ。
    if let Some(service) = current.service_type()
        && let Some(root) = root_vpath_for_service(service)
        && !chain.contains(&root)
    {
        chain.push(root);
    }

    // クラウド配下は「クラウドドライブ」セクション見出し（cloud://, #656）も祖先に含める。
    // 「クラウドか」は VirtualPath の単一定義（is_cloud, #777）へ寄せ、Physical 表現の
    // 疑似ルート（SharePoint ルート/サイト・OneDrive ルート）だけを併せて判定する。
    // ここも上と同じ理由で既出なら足さない。
    let cloud_root = VirtualPath::Physical(PathBuf::from(CLOUD_ROOT_PATH));
    if (current.is_cloud() || is_pseudo_cloud_root(current)) && !chain.contains(&cloud_root) {
        chain.push(cloud_root);
    }

    // ここまで「自分 → 祖先」の順で積んだため、最上位が先頭に来るよう反転する。
    chain.reverse();
    chain
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::SearchQuery;

    /// 祖先チェーンを正規 URL の並びへ落として比較しやすくする。
    fn urls(path: &VirtualPath) -> Vec<String> {
        ancestor_chain(path)
            .iter()
            .map(|p| p.to_canonical_url())
            .collect()
    }

    #[test]
    fn local_path_chains_up_to_drives_section() {
        let path = VirtualPath::from_string(r"C:\Users\test\Documents");
        let chain = ancestor_chain(&path);

        // 最上位は「ドライブ」セクション、末尾は自分自身
        assert_eq!(
            chain.first().map(|p| p.to_canonical_url()),
            Some("drives://".to_string())
        );
        assert_eq!(chain.last(), Some(&path));
        // drives:// > C:\ > C:\Users > C:\Users\test > C:\Users\test\Documents
        assert_eq!(chain.len(), 5);
    }

    #[test]
    fn drive_root_has_drives_section_as_only_ancestor() {
        let path = VirtualPath::from_string(r"C:\");
        // ローカルパスの正規 URL は file:/// 形式（display.rs）
        assert_eq!(
            urls(&path),
            vec!["drives://".to_string(), "file:///C:/".to_string()]
        );
    }

    /// WSL の実体は UNC の実パスなので、`parent()` を辿るだけで「WSL」セクションまで繋がる
    /// （クラウドのような補完は要らない）。#658。
    #[test]
    fn wsl_path_chains_up_to_wsl_section() {
        let path = VirtualPath::from_string(r"\\wsl.localhost\Ubuntu\home\user");
        let chain = ancestor_chain(&path);

        assert_eq!(
            chain.first().map(|p| p.to_canonical_url()),
            Some("wsl://".to_string()),
            "最上位は WSL セクション: {:?}",
            urls(&path)
        );
        assert_eq!(chain.last(), Some(&path));
        // wsl:// > \\wsl.localhost\Ubuntu > ...\home > ...\home\user
        assert_eq!(chain.len(), 4, "chain={:?}", urls(&path));
        assert_no_duplicates(&path);
    }

    /// #1489: 一般の UNC 共有ルートの親はサーバー `\\server`、その親はシェルの「ネットワーク」
    /// ノードなので、チェーンはネットワークノードから始まる（`drives://` は含まない）。
    /// #2107 では共有ルート自身から始まっていた。`drives://` を含まない点は変わらない——
    /// 含めるとツリー同期（`sync_tree_to_current`）が UNC 遷移のたびにドライブ一覧を
    /// `Reload` する。
    #[test]
    fn unc_share_chain_starts_at_the_network_node() {
        let path = VirtualPath::from_string(r"\\server\share\a\b");
        let chain = ancestor_chain(&path);

        assert_eq!(
            urls(&path),
            vec![
                "shell://::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}".to_string(),
                "file://server".to_string(),
                "file://server/share/".to_string(),
                "file://server/share/a".to_string(),
                "file://server/share/a/b".to_string(),
            ],
            "chain={:?}",
            urls(&path)
        );
        assert_eq!(chain.len(), 5, "chain={:?}", urls(&path));
        assert_eq!(chain.last(), Some(&path));
        assert!(
            !urls(&path).contains(&"drives://".to_string()),
            "drives:// はドライブレターしか含まない偽の階層なので含めない: {:?}",
            urls(&path)
        );
        assert_no_duplicates(&path);
    }

    /// WPD デバイス内のパスは `parent()` を辿るだけで「デバイス」セクション `devices://` まで
    /// 繋がる（実体が `Physical` の WSL と違い専用の補完は要らない）。#1401。
    #[test]
    fn wpd_path_chains_up_to_devices_section() {
        let path = VirtualPath::from_string("wpd://dev/a");
        assert_eq!(
            urls(&path),
            vec![
                "devices://".to_string(),
                "wpd://dev/".to_string(),
                "wpd://dev/a".to_string(),
            ]
        );
        assert_eq!(ancestor_chain(&path).last(), Some(&path));
        assert_no_duplicates(&path);
    }

    #[test]
    fn section_root_is_its_own_chain() {
        // セクション見出し自身は親を持たない（ops.rs で None）
        for root in [
            "drives://",
            "cloud://",
            "pinned://",
            "sync://",
            "wsl://",
            "devices://",
        ] {
            let path = VirtualPath::from_string(root);
            assert_eq!(urls(&path), vec![root.to_string()], "root={root}");
        }
    }

    /// チェーンに同じ階層が 2 回現れないこと。
    ///
    /// 先頭と末尾だけを見るテストでは、途中で祖先が丸ごと重複していても素通りしてしまう
    /// （実際に `cloud > root > cloud > root > child` を見逃した）。
    fn assert_no_duplicates(path: &VirtualPath) {
        let chain = ancestor_chain(path);
        for (i, a) in chain.iter().enumerate() {
            for b in chain.iter().skip(i + 1) {
                assert_ne!(a, b, "重複した階層がある: {:?}", urls(path));
            }
        }
    }

    #[test]
    fn google_drive_chain_is_exactly_cloud_root_then_child() {
        let root = VirtualPath::from_string("gdrive://root");
        let child = root
            .id_based_child("gdrive://abc123", "作業フォルダー")
            .expect("gdrive child");

        let chain = ancestor_chain(&child);

        // GD ルートの parent() は既に cloud:// を返すため、補完で重ねてはいけない。
        // 期待は cloud:// > Google Drive > 作業フォルダー のちょうど 3 段。
        assert_eq!(chain.len(), 3, "chain={:?}", urls(&child));
        assert_eq!(chain[0], VirtualPath::from_string("cloud://"));
        assert_eq!(chain[1], root);
        assert_eq!(chain[2], child);
        assert_no_duplicates(&child);
    }

    #[test]
    fn box_chain_is_exactly_cloud_root_then_child() {
        let root = VirtualPath::from_string("box://0");
        let child = root.id_based_child("box://999", "案件").expect("box child");

        let chain = ancestor_chain(&child);
        assert_eq!(chain.len(), 3, "chain={:?}", urls(&child));
        assert_eq!(chain[0], VirtualPath::from_string("cloud://"));
        assert_eq!(chain[1], root);
        assert_eq!(chain[2], child);
        assert_no_duplicates(&child);
    }

    #[test]
    fn pcloud_chain_is_exactly_cloud_root_then_child() {
        let root = VirtualPath::from_string("pcloud://d0");
        let child = root
            .id_based_child("pcloud://d999", "案件")
            .expect("pcloud child");

        let chain = ancestor_chain(&child);
        assert_eq!(chain.len(), 3, "chain={:?}", urls(&child));
        assert_eq!(chain[0], VirtualPath::from_string("cloud://"));
        assert_eq!(chain[1], root);
        assert_eq!(chain[2], child);
        assert_no_duplicates(&child);
    }

    #[test]
    fn cloud_roots_are_not_duplicated_for_any_service() {
        // parent() が cloud:// まで繋がる系（GD/Box/pCloud/Dropbox）で補完が二重にならないこと
        for root in [
            "gdrive://root",
            "box://0",
            "pcloud://d0",
            "https://www.dropbox.com/home",
        ] {
            let path = VirtualPath::from_string(root);
            let chain = ancestor_chain(&path);
            assert_eq!(
                chain.len(),
                2,
                "root={root} は cloud:// > 自分 の 2 段のはず: {:?}",
                urls(&path)
            );
            assert_eq!(chain[0], VirtualPath::from_string("cloud://"));
            assert_no_duplicates(&path);
        }
    }

    #[test]
    fn onedrive_root_gets_service_root_supplemented() {
        // OneDrive ルートは parent() が None で途切れるため、補完が効かないと
        // チェーンが自分 1 件だけになり、パンくずが上位階層を失う
        let path = VirtualPath::OneDrive {
            url: "https://graph.microsoft.com/v1.0/me/drive/root".to_string(),
        };
        let chain = ancestor_chain(&path);

        assert!(
            chain.len() >= 2,
            "parent() 断絶の補完が効いていない: {:?}",
            urls(&path)
        );
        assert_eq!(chain[0], VirtualPath::from_string("cloud://"));
        assert_eq!(chain.last(), Some(&path));
        assert_no_duplicates(&path);
    }

    /// 個人用 OneDrive のルート直下は、ドライブルート `https://onedrive.live.com` を挟んで
    /// 疑似ルートへ繋がる（#2790）。`parent()` が直下を親なしと返していた間は、ドライブルートが
    /// 抜けて `cloud:// > onedrive-root:// > 子` になっていた。
    #[test]
    fn onedrive_consumer_root_child_chains_through_drive_root() {
        let path = VirtualPath::from_string("https://onedrive.live.com/nf-verify-2781");
        assert_eq!(
            urls(&path),
            vec![
                "cloud://".to_string(),
                ONEDRIVE_ROOT_PATH.to_string(),
                "https://onedrive.live.com".to_string(),
                "https://onedrive.live.com/nf-verify-2781".to_string(),
            ]
        );
        assert_no_duplicates(&path);
    }

    #[test]
    fn cloud_section_is_topmost_for_pseudo_cloud_roots() {
        // Physical 表現の疑似ルートは is_cloud() が false なので、専用判定が効いていること
        for root in [SHAREPOINT_ROOT_PATH, ONEDRIVE_ROOT_PATH] {
            let path = VirtualPath::from_string(root);
            let urls = urls(&path);
            assert_eq!(
                urls.first(),
                Some(&"cloud://".to_string()),
                "pseudo root={root} should hang under cloud://, got {urls:?}"
            );
        }
    }

    #[test]
    fn search_chain_hangs_under_its_base() {
        let base = VirtualPath::from_string(r"C:\Users\test");
        let search = VirtualPath::Search {
            base: Box::new(base.clone()),
            query: Box::new(SearchQuery::new("report")),
        };

        let chain = ancestor_chain(&search);
        assert_eq!(chain.last(), Some(&search));
        // search:// の親は base なので、base のチェーンがそのまま前置される
        assert_eq!(chain[chain.len() - 2], base);
        assert_eq!(
            chain.first().map(|p| p.to_canonical_url()),
            Some("drives://".to_string())
        );
    }

    /// 共有リンクのパンくずに**存在しないノードを並べない**（#1796）。
    ///
    /// `parent()` が構造を割って書き戻していた頃、共有リンクの祖先チェーンは
    /// `%3Af%3A > %3Af%3A/s > %3Af%3A/s/Team > 自分` になっていた——どれも開けない場所で、
    /// パンくずのクリックとツリーの自動展開がそこへ行こうとする。ここが**ペイン側から見た
    /// 到達点**（[`ancestor_chain`] はパンくずとツリー同期が共有する唯一の並び）。
    ///
    /// `Some(自分自身)` を返す実装にすると上の `while let Some(parent)` が止まらないので、
    /// この形（`None` で打ち切る）でなければならない。
    #[test]
    fn sharing_link_chain_has_no_fabricated_ancestors() {
        for (url, service_root) in [
            (
                "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
                SHAREPOINT_ROOT_PATH,
            ),
            (
                "https://contoso-my.sharepoint.com/:f:/g/personal/u/Ec999?e=zz",
                ONEDRIVE_ROOT_PATH,
            ),
            ("https://1drv.ms/f/s!abcd?e=xyz", ONEDRIVE_ROOT_PATH),
        ] {
            let path = VirtualPath::from_string(url);
            let chain = urls(&path);
            assert_eq!(
                chain,
                vec![
                    CLOUD_ROOT_PATH.to_string(),
                    service_root.to_string(),
                    url.to_string(),
                ],
                "共有リンクの祖先は「クラウド > サービスルート > 自分」だけ: {url}"
            );
            assert_no_duplicates(&path);
        }
    }

    #[test]
    fn chain_is_never_empty() {
        // どのバリアントでも最低限「自分自身」は返る
        let path = VirtualPath::from_string("pinned://");
        assert_eq!(ancestor_chain(&path).len(), 1);
    }
}
