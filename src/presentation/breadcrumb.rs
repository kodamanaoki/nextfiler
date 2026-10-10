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
use crate::application::tag_manager::TagManager;
use crate::domain::file_system::FileItem;
use crate::domain::suspicious_name::display_safe;
use crate::domain::tag::TagId;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::tag_aggregate_filesystem::tag_display_name;
use crate::presentation::utils::section_display_name;
use std::path::Path;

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
///
/// 双方向制御文字は `<U+202E>` の綴りへ開く（#1987）。パンくずは末尾セグメントが今いる
/// フォルダー名そのもので、`資料\u{202E}` のような名前は帯の中の並びまで反転させる。
/// ローカライズ名や `address_bar_path()` を通る枝も同じ関数を通す——**どこを通って
/// できたラベルでも画面に出る前に 1 回**、が抜けを作らない形。
pub fn segment_label(segment: &VirtualPath) -> String {
    display_safe(&raw_segment_label(segment)).into_owned()
}

/// [`segment_label`] の決定規則そのもの（無害化の前）。
fn raw_segment_label(segment: &VirtualPath) -> String {
    // セクション見出し（pinned:// / drives:// / cloud://）とホームはレジストリの
    // ローカライズ名を単一ソースとする（#664）。
    if let Some(name) = section_display_name(segment) {
        return name;
    }

    // ツリー末尾の「ネットワーク」ノード。`\\server` の親としてチェーンの先頭に現れる（#1489）。
    // 解析名（`::{F02C…}`）がそのままラベルに出ないよう、ツリーと同じ名前を引く。
    if matches!(segment, VirtualPath::Shell(s) if s == crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME)
    {
        return crate::fl!("shell-network");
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

/// タグ集約（`tag://{id}`, #1318）のセグメントに**タグ名**を載せ直す。
///
/// [`segment_label`] だけでは出せない唯一の例外。ラベルの決定順は最後が
/// `address_bar_path()` で、タグの URL が持つのは安定 ID なので `tag://t1` がそのまま出る。
/// 名前は定義表を引かないと分からず、[`segment_label`] は `VirtualPath` だけを見る純粋関数な
/// ので、外から与える。
///
/// 出すのは**素の名前**（`タグ > 作業中`）。タブ名の `タグ: 作業中` を持ち込むと
/// 「タグ > タグ: 作業中」になる——親のセグメントが既に「タグ」で文脈を出しているので、
/// 葉が自前で文脈を繰り返す必要は無い（ツリーのノードと同じ表記になる）。名前そのものは
/// [`tag_display_name`] が単一ソース。
pub fn apply_tag_labels(segments: &mut [BreadcrumbSegment], store: Option<&TagManager>) {
    for segment in segments {
        if let VirtualPath::TagQuery { id } = &segment.target {
            // [`segment_label`] が済ませた無害化（#1987）を差し替えで戻さない。タグ名は
            // 利用者が付けて設定ファイル経由で持ち込まれる文字列なので、ここだけ素で置くと
            // 帯の中で唯一反転しうる枝になる（`breadcrumb_bar::accessible` が支援技術名に
            // 載せる先も同じ `label`）。
            segment.label =
                display_safe(&tag_display_name(store, &TagId::new(id.clone()))).into_owned();
        }
    }
}

/// 現在地からアドレス欄に出すもの一式（[`address_bar_view`] の結果）。
#[derive(Debug, Clone, PartialEq)]
pub struct AddressBarView {
    /// パンくずのセグメント列（通常時に見えている側）。
    pub segments: Vec<BreadcrumbSegment>,
    /// COMBOBOX の文字（編集モードで見える側）。
    pub text: String,
}

/// パンくずのセグメント列と COMBOBOX の文字を**同じ 1 か所で**決める（#2415）。
///
/// 両者は別々に組まれていて、Shell の場所（`shell:Desktop` / ごみ箱 / PC）では COMBOBOX だけが
/// `shell_name`（`ShellFileSystem::get_display_name`）を通り「デスクトップ」になる一方、
/// 通常時に見えているパンくずは [`segment_label`] → `file_name()` の生の解析名
/// `shell:Desktop` を出していた。入口（argv / IPC / Enter / 復元）はどれもこの呼び出しへ
/// 合流するので、直すのはここ 1 か所になる。
///
/// - Shell のセグメントは `shell_name` が引けた名前を [`display_safe`] に通して載せる。
///   引けない（空も含む）ときは [`segment_label`] のまま——空ラベルは作らない（#1073）。
///   移動先は `target`（`VirtualPath`）が持つので、名前に置き換えても行き先は変わらない。
/// - 現在地（葉）の表示名は 1 回だけ引いて、末尾セグメントと COMBOBOX で共有する。
///   呼ぶ側（`refresh_address_drive_bar`）は COMBOBOX の編集中スキップより**前に**これを呼ぶ
///   ——パンくずは編集中も追従させるので、葉の 1 回は編集中でも引く。祖先に Shell がある
///   入れ子（コントロール パネルの下位など）は、Shell の祖先 1 つにつき 1 回ずつ追加で引く。
///   祖先は `VirtualPath::parent()` が `\` で切った文字列なので、解析名として引けなければ
///   `None` で従来のラベルへ落ちる。
/// - COMBOBOX の文字の決定順は従来どおり「セクションのローカライズ名 → Shell の表示名 →
///   `address_bar_path()`」。こちらは編集の初期値なので無害化しない。
/// - タグ集約のセグメントは [`apply_tag_labels`] がタグ名へ載せ直す。
/// - 実パスの既知フォルダー（`C:\Users\<u>\Downloads` 等）のセグメントは `known_folder_name`
///   （`known_folder_names::localized_name`）が引けた名前を載せる（#2429）。タブ名（#2320）と同じ
///   表なので、同じ場所がタブでは「ダウンロード」、パンくずでは `Downloads` と食い違わない。
///   祖先も対象（`Downloads\sub` の「ダウンロード」）。COMBOBOX は編集できる実パスのまま。
pub fn address_bar_view(
    current: &VirtualPath,
    tags: Option<&TagManager>,
    shell_name: impl Fn(&str) -> Option<String>,
    known_folder_name: impl Fn(&Path) -> Option<String>,
) -> AddressBarView {
    let resolve = |parsing_name: &str| shell_name(parsing_name).filter(|n| !n.trim().is_empty());
    let leaf_shell_name = match current {
        VirtualPath::Shell(s) => resolve(s),
        _ => None,
    };

    let mut segments = build_segments(current);
    apply_tag_labels(&mut segments, tags);
    for segment in &mut segments {
        let name = match &segment.target {
            VirtualPath::Shell(_) if segment.target == *current => leaf_shell_name.clone(),
            VirtualPath::Shell(parsing_name) => resolve(parsing_name),
            VirtualPath::Physical(path) => known_folder_name(path).filter(|n| !n.trim().is_empty()),
            _ => None,
        };
        if let Some(name) = name {
            segment.label = display_safe(&name).into_owned();
        }
    }

    let text = section_display_name(current)
        .or(leaf_shell_name)
        .unwrap_or_else(|| current.address_bar_path());
    AddressBarView { segments, text }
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
/// `dirs` の並びは呼び出し元（列挙ジョブ）が決めた順を保つ。ただし既知フォルダー名へ載せ替えた
/// 項目だけは、その名前を並びの鍵にして入れ直す——列挙ジョブは実名（`Downloads`）で並べている
/// ので、そのままだと見えている「ダウンロード」が D の位置に混ざり、目で探せない（#2429）。
/// 載せ替えていない項目の鍵は列挙名のままなので、互いの順は変わらない。上限で切るのは並べた後。
///
/// 実パスの既知フォルダーは `known_folder_name` の名前を出す（#2429。選んだ先のパンくずと同じ
/// 名前）。ただし列挙が付けた名前が実フォルダー名と同じときだけ——違うならピン留めの別名など
/// 利用者が付けた名前なので、そちらを残す。
pub fn flyout_children(
    parent: &VirtualPath,
    dirs: &[FileItem],
    limit: usize,
    known_folder_name: impl Fn(&Path) -> Option<String>,
) -> FlyoutChildren {
    let listed: Vec<&FileItem> = dirs
        .iter()
        .filter(|dir| dir.name != "." && dir.name != "..")
        .collect();
    // 載せ替えていない項目（鍵＝列挙名）は列挙の順のまま並べ、載せ替えた項目は後で差し込む。
    let mut keyed: Vec<(String, FlyoutEntry)> = Vec::with_capacity(listed.len());
    let mut relabeled: Vec<(String, FlyoutEntry)> = Vec::new();
    for dir in &listed {
        let raw = dir.path.to_string_lossy();
        let target = parent
            .id_based_child(&raw, &dir.name)
            .unwrap_or_else(|| VirtualPath::from_string(&raw));
        // 表示名の優先順は「既知フォルダー名（列挙名が実名のとき）→ 列挙が付けた名前 →
        // セグメント規則」。列挙名を既知フォルダー名より下げないのは、ドライブの "C:\" や
        // pinned の別名など、パスからは復元できない名前があるため。空のときだけセグメント
        // 規則へ落とす。
        let known = match &target {
            VirtualPath::Physical(path)
                if target.file_name().as_deref() == Some(dir.name.as_str()) =>
            {
                known_folder_name(path).filter(|n| !n.trim().is_empty())
            }
            _ => None,
        };
        if let Some(name) = known {
            let label = display_safe(&name).into_owned();
            relabeled.push((name, FlyoutEntry { label, target }));
            continue;
        }
        let label = if dir.name.trim().is_empty() {
            segment_label(&target)
        } else {
            // 列挙が付けた名前はここが唯一の表示口なので、ここで無害化する（#1987）。
            display_safe(&dir.name).into_owned()
        };
        keyed.push((dir.name.clone(), FlyoutEntry { label, target }));
    }
    // 載せ替えた項目は、新しい名前を鍵に列挙ジョブと同じ比較（`jobs.rs` の
    // `a.name.cmp(&b.name)`）の位置へ差し込む。
    for (name, entry) in relabeled {
        let at = keyed
            .iter()
            .position(|(key, _)| *key > name)
            .unwrap_or(keyed.len());
        keyed.insert(at, (name, entry));
    }
    let entries: Vec<FlyoutEntry> = keyed
        .into_iter()
        .take(limit)
        .map(|(_, entry)| entry)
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

    /// #2107 / #1489: 一般の UNC 共有ルートのパンくずに「ドライブ」セクションは無い。先頭は
    /// ネットワークノード、次がサーバー（`\\server`）で、共有ルートのラベルは `file_name()` が
    /// `None` なので `address_bar_path()` の綴り `\\server\share` に落ちる（`C:\` と同じ経路）。
    /// ネットワークノード自身のラベルはローカライズ名（`shell-network`）で、解析名を出さない。
    #[test]
    fn unc_share_segments_end_with_the_share_root_with_its_full_spelling() {
        let path = VirtualPath::from_string(r"\\server\share\folder");
        let segments = build_segments(&path);

        let labels: Vec<&str> = segments.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(
            labels.len(),
            4,
            "ネットワーク > サーバー > 共有 > folder: {labels:?}"
        );
        assert!(
            !labels[0].starts_with("::{"),
            "ネットワークノードのラベルが解析名のまま: {:?}",
            labels[0]
        );
        assert!(!labels[0].is_empty());
        assert_eq!(
            labels[1..],
            ["server", r"\\server\share", "folder"],
            "「ドライブ」セクションは無い"
        );
        assert_eq!(
            segments[0].target,
            VirtualPath::Shell(crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME.to_string()),
        );
        assert_eq!(segments[1].target, VirtualPath::from_string(r"\\server"));
        assert_eq!(
            segments[2].target,
            VirtualPath::from_string(r"\\server\share\"),
            "共有のセグメントのクリック先は共有ルート自身（末尾 \\ 付き。Path::parent() の形）"
        );
        assert_eq!(segments.last().unwrap().target, path);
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

    /// 既知フォルダーの表が空の環境（英語環境と同じ）でのフライアウト。
    fn flyout_children_no_known(
        parent: &VirtualPath,
        dirs: &[FileItem],
        limit: usize,
    ) -> FlyoutChildren {
        flyout_children(parent, dirs, limit, |_| None)
    }

    /// #1987: 帯のラベルとフライアウトの項目名で双方向制御文字を開く。
    ///
    /// パンくずは 1 本の帯にセグメントが横並びになる面なので、1 つが反転すると隣の
    /// セグメントまで巻き込んで並びが崩れる。移動先は `target`（`VirtualPath`）が持っていて
    /// ラベルではないので、開いても行き先は変わらない——それも併せて見る。
    #[test]
    fn bidi_controls_are_opened_in_labels_but_not_in_targets() {
        let path = VirtualPath::from_string("C:\\Users\\資料\u{202E}");
        assert_eq!(segment_label(&path), "資料<U+202E>");

        let parent = VirtualPath::from_string(r"C:\Users");
        let dirs = [dir("資料\u{202E}", "C:\\Users\\資料\u{202E}")];
        let children = flyout_children_no_known(&parent, &dirs, FLYOUT_ITEM_LIMIT);
        assert_eq!(children.entries[0].label, "資料<U+202E>");
        assert_eq!(children.entries[0].target, path, "移動先まで開いている");
    }

    #[test]
    fn flyout_children_build_clickable_local_targets() {
        let parent = VirtualPath::from_string(r"C:\Users");
        let dirs = [
            dir("test", r"C:\Users\test"),
            dir("Public", r"C:\Users\Public"),
        ];
        let children = flyout_children_no_known(&parent, &dirs, FLYOUT_ITEM_LIMIT);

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
        let children = flyout_children_no_known(&parent, &dirs, FLYOUT_ITEM_LIMIT);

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
        let children = flyout_children_no_known(&parent, &dirs, FLYOUT_ITEM_LIMIT);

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
        let children = flyout_children_no_known(&parent, &dirs, 4);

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
        let children = flyout_children_no_known(&parent, &dirs, FLYOUT_ITEM_LIMIT);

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
        let children = flyout_children_no_known(&parent, &dirs, 2);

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
        let children = flyout_children_no_known(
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
        let children = flyout_children_no_known(&parent, &[dir("  ", r"C:\")], FLYOUT_ITEM_LIMIT);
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

    /// タグ集約（#1318）のパンくずは**タグ名**を出す。
    ///
    /// [`segment_label`] だけでは `tag://t1` という生の URL になる（ラベルの決定順の最後が
    /// `address_bar_path()` で、タグの URL が持つのは安定 ID だから）。タブが「タグ: 作業中」と
    /// 出すのと食い違うので、[`apply_tag_labels`] が定義表から載せ直す。
    ///
    /// 出すのは**素の名前**で、タブ名の「タグ: 作業中」ではない（親が既に「タグ」なので
    /// 葉が文脈を繰り返さない）。期待値は同じ解決経路（[`tag_display_name`]）から作る。
    #[test]
    fn tag_segments_show_the_tag_name_instead_of_the_raw_url() {
        use crate::domain::tag::TagColor;

        let store = TagManager::new();
        let tag = store.create("作業中", TagColor::Red).id;
        let mut segments = build_segments(&VirtualPath::TagQuery {
            id: tag.as_str().to_string(),
        });

        // 載せ直す前は生の URL。ここが変わったらこのテストの前提ごと見直す。
        let raw = segments.last().expect("末尾は自分自身").label.clone();
        assert_eq!(raw, format!("tag://{tag}"));

        apply_tag_labels(&mut segments, Some(&store));
        assert_eq!(
            segments.last().unwrap().label,
            tag_display_name(Some(&store), &tag)
        );
        // 見出し（`tag://`）は `Physical` の疑似ルートなので載せ直しの対象外。
        assert_eq!(segments.len(), 2, "見出し + 集約: {segments:?}");
        assert!(matches!(segments[0].target, VirtualPath::Physical(_)));
    }

    /// #1987: 載せ直したタグ名も無害化する。
    ///
    /// [`apply_tag_labels`] は [`segment_label`] が済ませた結果を**差し替える**唯一の経路
    /// なので、ここが素のままだと帯の中でこのセグメントだけ反転しうる（タグ名は利用者が
    /// 付けて設定ファイル経由で持ち込まれる文字列）。
    #[test]
    fn tag_segments_open_bidi_controls_too() {
        use crate::domain::tag::TagColor;

        let store = TagManager::new();
        let tag = store.create("作業中\u{202E}", TagColor::Red).id;
        let mut segments = build_segments(&VirtualPath::TagQuery {
            id: tag.as_str().to_string(),
        });
        apply_tag_labels(&mut segments, Some(&store));

        let label = &segments.last().unwrap().label;
        assert!(label.contains("<U+202E>"), "{label}");
        assert!(!label.contains('\u{202E}'), "制御文字が残っている: {label}");
    }

    /// ストアが無い（タグ機能が配線されていない）構成でも、生の URL のままにはしない。
    /// 定義を引けなければ ID へ落ちる（空文字にはしない, #487）。
    #[test]
    fn tag_segments_fall_back_to_the_id_without_a_store() {
        let mut segments = build_segments(&VirtualPath::TagQuery {
            id: "t9".to_string(),
        });
        apply_tag_labels(&mut segments, None);
        assert_eq!(
            segments.last().unwrap().label,
            tag_display_name(None, &TagId::new("t9"))
        );
    }

    // ===== アドレス欄一式（パンくず + COMBOBOX, #2415）=====

    /// 解析名 → 表示名の表を `shell_name` に見立てる（`ShellFileSystem::get_display_name` の代役）。
    fn shell_names(
        table: &'static [(&'static str, &'static str)],
    ) -> impl Fn(&str) -> Option<String> {
        move |parsing_name| {
            table
                .iter()
                .find(|(k, _)| *k == parsing_name)
                .map(|(_, v)| v.to_string())
        }
    }

    /// `shell:Desktop` のパンくずは生の解析名でなく表示名を出し、COMBOBOX と一致する。
    ///
    /// 修正前はパンくずだけが [`segment_label`] の `file_name()`＝`shell:Desktop` を出し、
    /// COMBOBOX（通常時は非表示）だけが「デスクトップ」だった。
    #[test]
    fn shell_segments_show_the_resolved_display_name() {
        let path = VirtualPath::from_string("shell:Desktop");
        // 前提: 載せ直す前のラベルは生の解析名。ここが変わったらこのテストの前提ごと見直す。
        assert_eq!(segment_label(&path), "shell:Desktop");

        let view = address_bar_view(
            &path,
            None,
            shell_names(&[("shell:Desktop", "デスクトップ")]),
            no_known_folder_lookup,
        );
        assert_eq!(view.segments.len(), 1, "{:?}", view.segments);
        assert_eq!(view.segments[0].label, "デスクトップ");
        assert_eq!(
            view.segments[0].target, path,
            "移動先は名前でなく元の場所のまま"
        );
        assert_eq!(view.text, "デスクトップ");
    }

    /// 入れ子の Shell（コントロール パネルの下位など）は祖先のセグメントも表示名になり、
    /// 末尾のラベルと COMBOBOX が同じ名前を出す。片方だけ解決する退行で落ちる。
    #[test]
    fn breadcrumb_and_combo_agree_for_shell_locations() {
        const CP: &str = "::{26EE0668-A00A-44D7-9371-BEB064C98683}";
        const ALL: &str = r"::{26EE0668-A00A-44D7-9371-BEB064C98683}\0";
        let path = VirtualPath::from_string(ALL);
        let view = address_bar_view(
            &path,
            None,
            shell_names(&[
                (CP, "コントロール パネル"),
                (ALL, "すべてのコントロール パネル項目"),
            ]),
            no_known_folder_lookup,
        );

        let labels: Vec<&str> = view.segments.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(
            labels,
            ["コントロール パネル", "すべてのコントロール パネル項目"]
        );
        assert_eq!(view.segments[0].target, VirtualPath::from_string(CP));
        assert_eq!(view.segments.last().unwrap().label, view.text);
    }

    /// 表示名が引けない（`None` / 空）ときは従来のラベルへ落ちる。空ラベルは `DrawTextW` を
    /// 空スライスで呼ばせる（#1073）ので作らない。COMBOBOX も `address_bar_path()` へ落ちる。
    #[test]
    fn unresolvable_shell_segment_falls_back_to_raw_label() {
        let path = VirtualPath::from_string("shell:Desktop");
        for names in [&[][..], &[("shell:Desktop", "  ")][..]] {
            let view = address_bar_view(&path, None, shell_names(names), no_known_folder_lookup);
            assert_eq!(view.segments[0].label, "shell:Desktop");
            assert_eq!(view.text, path.address_bar_path());
        }
    }

    /// 載せ直した表示名も無害化する（#1987）。[`segment_label`] が済ませた無害化を差し替えで
    /// 戻さない。COMBOBOX は編集の初期値なので素のまま。
    #[test]
    fn resolved_shell_name_is_display_safe() {
        let path = VirtualPath::from_string("shell:Desktop");
        let view = address_bar_view(
            &path,
            None,
            shell_names(&[("shell:Desktop", "机\u{202E}")]),
            no_known_folder_lookup,
        );
        assert_eq!(view.segments[0].label, "机<U+202E>");
        assert_eq!(view.text, "机\u{202E}");
    }

    /// Shell 以外は `shell_name` を引かず、既知フォルダーでなければ従来の [`build_segments`] +
    /// [`apply_tag_labels`] と同じ結果になる（非回帰）。
    #[test]
    fn non_shell_locations_are_unchanged() {
        let local = VirtualPath::from_string(r"C:\Users\test");
        let view = address_bar_view(
            &local,
            None,
            |_| panic!("Shell 以外で表示名を引いた"),
            |_| None,
        );
        assert_eq!(view.segments, build_segments(&local));
        assert_eq!(view.text, local.address_bar_path());

        let tag = VirtualPath::TagQuery {
            id: "t9".to_string(),
        };
        let mut expected = build_segments(&tag);
        apply_tag_labels(&mut expected, None);
        let view = address_bar_view(&tag, None, |_| None, |_| None);
        assert_eq!(view.segments, expected);
    }

    // ===== 既知フォルダーのローカライズ名（#2429）=====

    /// Shell の場所では既知フォルダーの表を引かない（Physical 以外は対象外）。
    fn no_known_folder_lookup(path: &Path) -> Option<String> {
        panic!(
            "Physical 以外で既知フォルダーの名前を引いた: {}",
            path.display()
        )
    }

    /// `known_folder_names::localized_name` の代役。`C:\Users\u\Downloads` だけが既知フォルダー。
    fn known_folders(name: &'static str) -> impl Fn(&Path) -> Option<String> {
        move |path| (path == Path::new(r"C:\Users\u\Downloads")).then(|| name.to_string())
    }

    /// 既知フォルダーそのものの末尾セグメントはローカライズ名（タブ名と同じ）。COMBOBOX は
    /// 編集できる実パスのまま、移動先も実パスのまま。
    #[test]
    fn known_folder_segment_uses_localized_name() {
        let path = VirtualPath::from_string(r"C:\Users\u\Downloads");
        let view = address_bar_view(&path, None, |_| None, known_folders("ダウンロード"));
        let last = view.segments.last().unwrap();
        assert_eq!(last.label, "ダウンロード");
        assert_eq!(last.target, path, "移動先は名前でなく実パスのまま");
        assert_eq!(view.text, path.address_bar_path());
        assert_eq!(view.text, r"C:\Users\u\Downloads");
        // 既知フォルダーでない祖先は実フォルダー名のまま。
        assert_eq!(view.segments[view.segments.len() - 2].label, "u");
    }

    /// 既知フォルダーの配下では、祖先のセグメントがローカライズ名になり葉は実名のまま。
    /// 葉だけを差し替える実装で落ちる。
    #[test]
    fn known_folder_ancestor_segment_uses_localized_name() {
        let path = VirtualPath::from_string(r"C:\Users\u\Downloads\sub");
        let view = address_bar_view(&path, None, |_| None, known_folders("ダウンロード"));
        let labels: Vec<&str> = view.segments.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels[labels.len() - 2..], ["ダウンロード", "sub"]);
        assert_eq!(
            view.segments[labels.len() - 2].target,
            VirtualPath::from_string(r"C:\Users\u\Downloads")
        );
        assert_eq!(view.text, r"C:\Users\u\Downloads\sub");
    }

    /// 載せた既知フォルダー名も無害化する（#1987）。空の名前では差し替えない（#1073）。
    #[test]
    fn known_folder_label_is_display_safe_and_never_empty() {
        let path = VirtualPath::from_string(r"C:\Users\u\Downloads");
        let view = address_bar_view(&path, None, |_| None, known_folders("ダウン\u{202E}"));
        assert_eq!(view.segments.last().unwrap().label, "ダウン<U+202E>");

        let view = address_bar_view(&path, None, |_| None, known_folders("  "));
        assert_eq!(view.segments.last().unwrap().label, "Downloads");
    }

    /// フライアウトの子も既知フォルダーはローカライズ名（選んだ先のパンくずと同じ名前）。
    /// 既知フォルダーでない兄弟は列挙の名前のまま。
    #[test]
    fn flyout_child_known_folder_uses_localized_name() {
        let parent = VirtualPath::from_string(r"C:\Users\u");
        let dirs = [
            dir("Downloads", r"C:\Users\u\Downloads"),
            dir("work", r"C:\Users\u\work"),
        ];
        let children = flyout_children(
            &parent,
            &dirs,
            FLYOUT_ITEM_LIMIT,
            known_folders("ダウンロード"),
        );
        let labels: Vec<&str> = children.entries.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["work", "ダウンロード"]);
        assert_eq!(
            children.entries[1].target,
            VirtualPath::from_string(r"C:\Users\u\Downloads")
        );
    }

    /// 載せ替えた項目は見えている名前の位置へ並び直す（列挙ジョブは実名で並べているので、
    /// そのままだと「ダウンロード」が D の位置に混ざる）。載せ替えていない項目どうしの順は
    /// 列挙のまま——並べ直していない入力（`b`, `a`）も崩さない。上限は並べた後で切る。
    #[test]
    fn flyout_relabeled_child_moves_to_its_displayed_name_position() {
        let parent = VirtualPath::from_string(r"C:\Users\u");
        let dirs = [
            dir("Desktop", r"C:\Users\u\Desktop"),
            dir("Downloads", r"C:\Users\u\Downloads"),
            dir("b", r"C:\Users\u\b"),
            dir("a", r"C:\Users\u\a"),
        ];
        let children = flyout_children(
            &parent,
            &dirs,
            FLYOUT_ITEM_LIMIT,
            known_folders("ダウンロード"),
        );
        let labels: Vec<&str> = children.entries.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["Desktop", "b", "a", "ダウンロード"]);

        let capped = flyout_children(&parent, &dirs, 2, known_folders("ダウンロード"));
        let labels: Vec<&str> = capped.entries.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["Desktop", "b"]);
        assert_eq!(capped.dropped, 2);
    }

    /// フライアウトに載せた既知フォルダー名も無害化し（#1987）、空の名前では載せ替えない（#1073）。
    #[test]
    fn flyout_known_folder_label_is_display_safe_and_never_empty() {
        let parent = VirtualPath::from_string(r"C:\Users\u");
        let dirs = [dir("Downloads", r"C:\Users\u\Downloads")];
        let children = flyout_children(
            &parent,
            &dirs,
            FLYOUT_ITEM_LIMIT,
            known_folders("ダウン\u{202E}"),
        );
        assert_eq!(children.entries[0].label, "ダウン<U+202E>");

        let children = flyout_children(&parent, &dirs, FLYOUT_ITEM_LIMIT, known_folders("  "));
        assert_eq!(children.entries[0].label, "Downloads");
    }

    /// 列挙が実フォルダー名と違う名前を付けた子（ピン留めの別名など）は、利用者が付けた名前を
    /// 残す。既知フォルダー名で上書きする実装で落ちる。
    #[test]
    fn flyout_child_keeps_custom_alias() {
        let parent = VirtualPath::from_string("pinned://");
        let dirs = [dir("DL", r"C:\Users\u\Downloads")];
        let children = flyout_children(
            &parent,
            &dirs,
            FLYOUT_ITEM_LIMIT,
            known_folders("ダウンロード"),
        );
        assert_eq!(children.entries[0].label, "DL");
    }
}
