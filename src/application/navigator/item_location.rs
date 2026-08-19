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

/// 項目が「別の場所の実体」を指す合成一覧か（`pinned://` / 検索結果 / `tag://{id}`）。
///
/// 足し忘れると、集約ビュー上で付けたタグが `join` 由来のゴミキーへ入り、元の場所では
/// 付いていないように見える。
///
/// この述語は正規 URL の導出以外にも効く（#1644）。合成一覧では **move の Undo 戻し先が
/// 1 つに定まらない**（`selection_src_parent`）——項目ごとに親が違うので、カレント
/// （`pinned://` / `search://…`）を返すとどこも指さない文字列が戻し転送の宛先になる。
pub fn is_synthetic_listing(current: &VirtualPath) -> bool {
    if matches!(current, VirtualPath::Search { .. }) {
        return true;
    }
    is_cross_fs_listing(current)
}

/// 項目ごとに**出所 FS が違いうる**一覧か（#1644 / #1318）。`pinned://` と `tag://{id}`。
///
/// [`is_synthetic_listing`] との差は**検索結果**で、こちらには含めない。検索は
/// 「1 つの基底 FS を再帰走査した結果」なので、項目の FS は必ずその基底 1 つ——ペインが
/// 持つ `SearchFileSystem` が基底へ委譲する形が正しい。
///
/// # なぜ検索を混ぜてはいけないか
///
/// 検索結果の項目パスは**その項目自身の FS を表さない**。ごみ箱を基点にした検索（#1586）の
/// 行が持つのは `C:\$Recycle.Bin\…\$R…` という**ローカルの物理パス**で、基底 FS は
/// `ShellFileSystem` である。アーカイブ基点の検索も同様に `書庫.zip\内部` の形で、
/// `VirtualPath::from_string` はこれをアーカイブとして解釈しない（ローカルへ落ちる）。
/// 項目ごとに引き直すと、**基点を見なければ分からない出所 FS を取り違える**。
///
/// タグの横断集約（`tag://{id}`, #1318）は本当に項目ごとに FS が違う（ローカルとクラウドの
/// タグが同じ一覧に並ぶ）ので、こちらに入る。**「タグ」セクション見出し（`tag://`）は入らない**
/// ——あちらの子はタグそのもの（`tag://{id}`）で、実体を指す項目ではないため、
/// [`is_section_listing`] が対象外として弾くのが正しい。
pub fn is_cross_fs_listing(current: &VirtualPath) -> bool {
    match current {
        VirtualPath::Physical(p) => {
            p.to_string_lossy() == crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH
        }
        VirtualPath::TagQuery { .. } => true,
        _ => false,
    }
}

/// カレントがセクション見出し（`drives://` 等）か。判定はスキームレジストリの単一ソースへ委ねる。
fn is_section_listing(current: &VirtualPath) -> bool {
    matches!(current, VirtualPath::Physical(p)
        if super::is_section_root(&p.to_string_lossy()))
}

/// 一覧の 1 項目を、**アイテムの同一性**を表すキーへ直す（#1317）。導出できない場所なら `None`。
///
/// タグの付与先はこちらを使う。[`item_canonical_url`] との違いはフラット ID のクラウド
/// （Google Drive / Box）だけで、そこでは**その項目自身の不透明 ID** をキーにする。
///
/// # なぜ「行ける場所」と分けるのか
///
/// ピン留め（#657）が欲しいのは**そこへ行ける表現**なので、Google Drive の正規 URL は
/// `gdrive://root:Google%20Drive/abc123:報告書` のように祖先と表示名を連ねた形になる。これを
/// タグのキーに使うと、**ファイルを 1 回リネームしただけでキーが変わり、付けたタグが黙って
/// 外れる**（移動でも同じ）。検索結果の一覧では項目が `gdrive://abc123` の形で届くため、
/// 同じファイルなのに通常閲覧時と別のキーになる、という食い違いも出る。
///
/// 不透明 ID はそのファイル自身を指し、名前にも置き場所にも依らない。タグが欲しいのは
/// まさにその同一性なので、こちらを採る。
///
/// ローカル・その他の FS では [`item_canonical_url`] と同じ値になる（パスが同一性そのもの）。
/// そちらの移動追従は #1319 が扱う。
pub fn item_identity_key(current: &VirtualPath, item: &FileItem) -> Option<String> {
    if matches!(
        current,
        VirtualPath::GoogleDrive { .. } | VirtualPath::Box { .. }
    ) {
        // `item.path` は `gdrive://{id}` / `box://{id}`。表示名セグメントを持たないので、
        // `from_string` → `to_canonical_url` の往復で ID だけの正規形に落ちる。合成一覧
        // （検索結果）から来た同じ項目も、この経路で同じ文字列になる。
        return Some(VirtualPath::from_string(&item.path.to_string_lossy()).to_canonical_url());
    }
    item_canonical_url(current, item)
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
        let url =
            item_canonical_url(&search, &item("a.txt", r"C:\work\sub\a.txt")).expect("検索結果");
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
        let url = item_canonical_url(&current, &item("report.docx", "box://99887")).expect("Box");
        assert!(url.contains("99887"), "{url}");
    }

    /// タグのキー（#1317）は、フラット ID のクラウドでは**項目自身の ID だけ**になる。
    ///
    /// 「行ける場所」（表示名を連ねた形）をキーにすると、ファイルをリネームした瞬間にキーが
    /// 変わって付けたタグが黙って外れる。検索結果から来た同じ項目とも食い違う。
    #[test]
    fn the_tag_key_of_a_flat_id_cloud_item_is_just_its_id() {
        let browsing = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        let it = item("報告書.docx", "gdrive://abc123");

        let navigable = item_canonical_url(&browsing, &it).expect("行ける場所");
        let identity = item_identity_key(&browsing, &it).expect("同一性キー");
        assert_ne!(navigable, identity, "2 つは別物であるべき");
        assert_eq!(identity, "gdrive://abc123");

        // リネーム後も同じキー。「行ける場所」のほうは変わってしまう。
        let renamed = item("最終報告書.docx", "gdrive://abc123");
        assert_eq!(
            item_identity_key(&browsing, &renamed).as_deref(),
            Some("gdrive://abc123")
        );
        assert_ne!(
            item_canonical_url(&browsing, &renamed).as_deref(),
            Some(navigable.as_str())
        );

        // 検索結果から来た同じ項目とも一致する。
        let search = VirtualPath::from_string("search://gdrive://root?q=report");
        assert_eq!(
            item_identity_key(&search, &it).as_deref(),
            Some("gdrive://abc123")
        );

        // Box も同じ規則。
        let box_dir = VirtualPath::Box {
            segments: vec![("0".into(), "Box".into())],
        };
        assert_eq!(
            item_identity_key(&box_dir, &item("report.docx", "box://99887")).as_deref(),
            Some("box://99887")
        );
    }

    /// ローカルではタグのキーと「行ける場所」は同じ（パスが同一性そのもの）。
    #[test]
    fn the_tag_key_of_a_local_item_matches_its_location() {
        let dir = physical(r"C:\work");
        let it = item("a.txt", r"C:\work\a.txt");
        assert_eq!(item_identity_key(&dir, &it), item_canonical_url(&dir, &it));
    }

    /// 検索結果は「合成一覧」だが「横断集約一覧」ではない（#1644）。
    ///
    /// 2 つを 1 つの述語で兼ねると、転送の出所 FS を**項目パスから**引き直すことになる。
    /// 検索結果の項目パスはその項目自身の FS を表さない——ごみ箱基点の検索（#1586）の行は
    /// `C:\$Recycle.Bin\…\$R…` というローカルの物理パスだが、基底 FS は `ShellFileSystem` で、
    /// アーカイブ基点の検索の `書庫.zip\内部` を `from_string` はアーカイブとして解釈しない。
    /// どちらも「基点を見なければ分からない」ので、検索は基底 1 つに委ねる側へ残す。
    #[test]
    fn a_search_listing_is_synthetic_but_not_cross_fs() {
        let search = VirtualPath::from_string("search://file:///C:/work?q=report");
        assert!(matches!(search, VirtualPath::Search { .. }), "{search:?}");
        assert!(is_synthetic_listing(&search), "検索は合成一覧");
        assert!(!is_cross_fs_listing(&search), "検索は横断集約一覧ではない");

        // ピン留めは両方とも真（項目ごとに FS が違いうる本命）。
        let pinned = physical("pinned://");
        assert!(is_synthetic_listing(&pinned));
        assert!(is_cross_fs_listing(&pinned));

        // 普通のフォルダーはどちらでもない。
        let dir = physical(r"C:\work");
        assert!(!is_synthetic_listing(&dir));
        assert!(!is_cross_fs_listing(&dir));
    }

    /// タグの**集約**（`tag://{id}`）は両方とも真、**見出し**（`tag://`）はどちらも偽（#1318）。
    ///
    /// 同じスキームの 2 段を 1 つの述語で兼ねてはいけない。見出しの子はタグそのもの
    /// （実体を指さない合成ノード）なので、正規 URL の導出も転送の出所解決も成り立たない
    /// ——`item_canonical_url` は見出しをセクションとして `None` に落とすのが正しい。
    #[test]
    fn a_tag_aggregate_is_cross_fs_but_its_section_header_is_not() {
        let aggregate = VirtualPath::from_string("tag://t1");
        assert!(
            matches!(aggregate, VirtualPath::TagQuery { .. }),
            "{aggregate:?}"
        );
        assert!(is_synthetic_listing(&aggregate), "集約は合成一覧");
        assert!(is_cross_fs_listing(&aggregate), "集約は横断集約一覧");

        let header = VirtualPath::from_string("tag://");
        assert!(matches!(header, VirtualPath::Physical(_)), "{header:?}");
        assert!(!is_synthetic_listing(&header), "見出しは合成一覧ではない");
        assert!(
            !is_cross_fs_listing(&header),
            "見出しは横断集約一覧ではない"
        );
        assert_eq!(
            item_canonical_url(&header, &item("作業中", "tag://t1")),
            None,
            "見出しの子は正規 URL を持たない（セクションとして対象外）"
        );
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
