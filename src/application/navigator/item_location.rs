//! 一覧の 1 項目を、保存・照合に使える**正規 URL**へ直す（#657 / #1317）。
//!
//! ピン留め（#657）とファイルタグ（#1317）は、どちらも「一覧で選んだ項目」を
//! `VirtualPath::to_canonical_url()` の文字列で覚える。導出をそれぞれの入口で書くと、
//! 下に並ぶ例外のどれかを片方だけ取りこぼす——**取りこぼしは入口の数だけ再発する**ので、
//! 導出はこの 1 関数に閉じる。
//!
//! 素朴に `current.join(&item.name)` としてよいのは、カレントが実体を持つ普通のフォルダーの
//! ときだけで、次の 4 種は別扱いが要る:
//!
//! - **合成一覧**（`pinned://` / `search://` / `tag://{id}`）: 項目は別の場所の実体を指しており、
//!   `item.path` は現在地の子ではない。`join` すると `"pinned://\名前"` のようなどこも
//!   指さない文字列になる。**さらに `search://` は 2 段**——行が持つのは基底 FS の
//!   **境界パス**であって正規 URL ではないため、基点の側から復元する（#1774）。
//!   境界形と正規 URL が食い違うのは SFTP / FTP / WebDAV / S3 / アーカイブで、そこでは
//!   `from_string` がローカルパスと読み、通常閲覧とは別のキーになる。
//! - **フラット ID のクラウド**（Google Drive / Box）: 項目のアドレスは表示名ではなく
//!   不透明 ID。`join(&item.name)` は表示名を ID の位置へ連結してしまい、API は 404 を返す
//!   （#774 と同じ罠）。ID から child を組む＝ダブルクリックのナビゲーションと同じ規則。
//! - **セクション見出し**（`drives://` / `cloud://` / `wsl://` / `home://`）: 配下の項目は
//!   `join` で導出できない合成ノード。対象外（`None`）とし、判定はスキームレジストリへ
//!   委ねるのでセクションが増えてもここは変わらない（#658 で `wsl://` を個別列挙から
//!   取りこぼした）。
//! - **不透明な共有リンク**（`/:f:/s/…` / `/:f:/g/…` / `1drv.ms/…` / Dropbox の
//!   `…/scl/fo/…`, #1808 / #1806）: 配下が無いので
//!   `join` 自体が `None` を返す。行の側が Graph の `webUrl`＝解決済みの正規 URL を持って
//!   いるので、そちらをロケーションとして使う（合成一覧と同じ形だが、理由は「項目ごとに
//!   FS が違う」ではなく「カレントが階層を持たない」）。

use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::VirtualPath;
use std::path::Path;

/// カレント `current` を表示中の一覧にある `item` の正規 URL。導出できない場所なら `None`。
///
/// `item` の種別（ファイル／ディレクトリ）は問わない。ディレクトリだけを対象にしたい
/// 呼び出し側（ピン留め）は、呼ぶ前に自分で絞る。
pub fn item_canonical_url(current: &VirtualPath, item: &FileItem) -> Option<String> {
    canonical_url_of(current, &item.name, &item.path)
}

/// [`item_canonical_url`] と同じ規則を、`FileItem` を組まずに `(表示名, ロケーション)` から引く。
///
/// 導出が読むのは元から名前とパスの 2 つだけ。項目列（`TransferSource`）しか手元に無い
/// 呼び出し側（#1319 の転送追従）が、一覧の `FileItem` を**引き直さずに**同じ規則を通せる
/// ようにするための口——同じ材料から 2 度導く形にすると、片方だけ更新し忘れる（#1645）。
pub fn canonical_url_of(current: &VirtualPath, name: &str, path: &Path) -> Option<String> {
    Some(child_location_of(current, name, path)?.to_canonical_url())
}

/// 一覧の 1 項目が指す**ロケーション**。導出できない場所なら `None`。
/// [`canonical_url_of`] はこれを [`VirtualPath::to_canonical_url`] したもの。
///
/// # 文字列へ落とさずに欲しい呼び出し側がある
///
/// 内部 D&D の宛先（フォルダー行, `resolve_drop_target`）は、行の `item.path` を
/// `VirtualPath::from_string` するだけでは足りない——接続型 FS の項目パスは
/// `/home/alice/sub` という **FS 境界形**なので、そう解釈すると `Physical` に化けて出所の
/// スキームを失う。転送そのものは同じ境界パスを渡すので成功してしまい、**タグの追従
/// （#1319）だけが `file:///home/alice/sub/a.txt` という誰も指さないキーへ流れる**。
///
/// カレントから組めば、フラット ID のクラウドの ID 規約も含めて 1 つの規則で決まる。
pub fn child_location_of(current: &VirtualPath, name: &str, path: &Path) -> Option<VirtualPath> {
    // 検索結果の行が持つのは**基底 FS の境界パス**で、それ自身の正規 URL ではない（#1774）。
    // 基点は 1 つに決まっているので、そこからロケーションを復元する。
    if let VirtualPath::Search { .. } = current {
        return Some(row_location_of(current, path));
    }
    // 項目ごとに出所 FS が違う一覧（`pinned://` / `tag://{id}`）の項目は、それ自身が完全な
    // ロケーション。復元する基点が無い代わりに、行の値がすでに正規 URL になっている。
    if is_synthetic_listing(current) {
        return Some(VirtualPath::from_string(&path.to_string_lossy()));
    }
    if current.is_shell() || is_section_listing(current) {
        return None;
    }
    Some(match current {
        VirtualPath::GoogleDrive { .. } => flat_id_child(current, name, path, "gdrive://"),
        VirtualPath::Box { .. } => flat_id_child(current, name, path, "box://"),
        VirtualPath::PCloud { .. } => flat_id_child(current, name, path, "pcloud://"),
        // Seafile のルート直下は表示名（ライブラリ名）と境界パスの区間（repo_id）が別物
        // （#2537）。名前で join すると同一性キーが表示名で組まれ、同名ライブラリが同じキーに
        // 畳まれる。行の境界パスから組む。
        VirtualPath::Seafile { .. } => current.sibling_from_fs_path(path),
        // MEGA（#2536）は**全階層で**表示名≠区間（区間は常にノードハンドルで、同じ親に同名の
        // ノードが並びうる）。名前で join するとハンドルでない区間を組んでしまう。
        VirtualPath::Mega { .. } => current.sibling_from_fs_path(path),
        // 配下を持たない場所（不透明な共有リンク、#1808）は名前で子を組めない。共有リンク
        // 経由の一覧の行は Graph の `webUrl` を持つ＝**行の値がそれ自体で完全なロケーション**
        // なのでそちらを使う（`VirtualPath::child_for_listing_item` と同じ吸収の仕方）。
        _ => current
            .join(name)
            .unwrap_or_else(|| VirtualPath::from_string(&path.to_string_lossy())),
    })
}

/// 一覧の 1 行が持つ `path`（FS 境界パス）を、**行が持つ表示形を保ったまま**ロケーションへ直す。
///
/// 接続型 FS（SFTP / FTP / WebDAV / S3）とアーカイブの行は `/home/alice/a.txt` や書庫内パス
/// `sub/f.txt` という**境界形**を持ち、`VirtualPath::from_string` で読むと `Physical` に化けて
/// スキーム・ホスト・ポートを失う。カレント（検索結果なら基点）から組めば所在が残る。
///
/// [`child_location_of`] との使い分け: あちらは同一性キー用で、`join(name)` で子を組み直し、
/// 組めない場所は `None` にする。こちらは**行の値を信じる全域規則**で、境界形と正規 URL が
/// 食い違う FS だけを組み直し、他は `from_string` に落ちる（値は従来と同一）。Physical の
/// `\\?\` や Graph の `webUrl` を `join(name)` で組み直さないのはそのため。`None` は返さない
/// （Shell やセクション見出しも `from_string` に落ちる＝従来どおり）。
pub fn row_location_of(current: &VirtualPath, path: &Path) -> VirtualPath {
    match current {
        VirtualPath::Search { base, .. } => base.sibling_from_fs_path(path),
        _ => current.sibling_from_fs_path(path),
    }
}

/// 自動付与ルールの「場所」の限定（#1455）を判定するための**祖先の証人**。
/// 判定できる材料が無いなら `None`。
///
/// 普通は項目の所在（[`item_canonical_url`]）そのもの。これが同一性キーでは駄目なのは、
/// フラット ID のクラウド（Google Drive / Box）の同一性キーが項目自身の不透明 ID
/// （`gdrive://abc123`）＝祖先を持たないためで、そちらで祖先を辿ると場所を限定したルールが
/// 全件外れる。
///
/// # 検索結果では行だけから祖先を組めない
///
/// 検索結果の行から所在を組むと [`VirtualPath::sibling_from_fs_path`] を通るが、フラット ID の
/// クラウドはそこで `from_string("gdrive://{id}")` へ落ちる——**行の `path` に祖先が無い**。
///
/// そこで**列挙が降りた道を読む**（#1947）。[`RelativeLocation::location`] が所在フォルダーの
/// 正規ロケーションを運んでいるので、そこから項目の子を組めば通常閲覧と同じ値になる。
/// 所在そのものが無い（`relative_dir` が `None`）＝**基点直下**なので、基点から組む。
///
/// 運べなかった producer では、従来どおり**基点で代表する**。再帰列挙が返す項目はすべて
/// 基点の配下なので、基点が限定の配下にあるなら項目もすべてそうである。この形は「基点が
/// 限定の配下にある」ときしか正確でなく、基点が限定より上にあると一致しうる項目を落とすが、
/// **確かめられないものを除外する**という更新日時と同じ倒し方で、過剰に付けるより安全である。
///
/// ## 「所在が無い」を基点直下として扱ってよい理由
///
/// `relative_dir` の `None` は「所在＝起点そのもの」という既存の契約（`compute_roles` の
/// 「場所」列が空欄になる形）だが、Box のサーバーサイド検索では `path_collection` を欠く
/// 応答でも `None` になりうる——そこでは所在が本当は分からない。それでも基点から組んでよい
/// のは、この値の用途が [`is_key_at_or_under`] だけで、結果が**基点で代表したときと一致する**
/// から: 限定が基点と同じか上なら真（Box の検索は `ancestor_folder_ids` で基点配下に限られる
/// ので正しい）、限定が基点より深ければ `{基点}/{id}:{名前}` はその配下に入らないので偽。
///
/// [`RelativeLocation::location`]: crate::domain::file_system::RelativeLocation::location
///
/// # 証人が無い場合
///
/// 横断集約（`tag://{id}`）やピン留めの一覧は、項目ごとに出所が違って基点が無い。行の値が
/// フラット ID なら祖先を辿る手が無く、`None`（場所つきルールは一致しない）になる。場所を
/// 持たないルールはこの値を見ないので、そちらは通常どおり効く。
pub fn scope_witness(current: &VirtualPath, item: &FileItem) -> Option<String> {
    if let VirtualPath::Search { base, .. } = current
        && matches!(
            **base,
            VirtualPath::GoogleDrive { .. } | VirtualPath::Box { .. } | VirtualPath::PCloud { .. }
        )
    {
        let dir = match item.relative_dir.as_ref() {
            None => Some(base.as_ref()),
            Some(rel) => rel.location(),
        };
        return match dir {
            Some(dir) => canonical_url_of(dir, &item.name, &item.path),
            None => Some(base.to_canonical_url()),
        };
    }
    item_canonical_url(current, item)
}

/// 検索結果（`search://`）の 1 項目を**複製する先**——その項目自身の親フォルダー（#2261）。
/// 導出できない、または複製先にすべきでない場所なら `None`。
///
/// 複製はカレントへ置く操作だが、検索結果のカレントはどこも指さない合成ロケーションなので、
/// 通常ビューと同じ規則（`pane.get_current_path()`）を使うと壊れる。ここでは行の側から
/// 「元あった場所」を求め、そこを複製先にする。
///
/// - **ごみ箱を基点にした検索**（[`VirtualPath::is_recycle_bin`]）は `None`。ごみ箱の中へは
///   複製を作れない。
/// - **フラット ID のクラウド**（Google Drive / Box）は行の `path` に祖先が無く
///   （`gdrive://{id}`）、`sibling_from_fs_path` では親を復元できない。[`scope_witness`] と
///   同じ理由で**列挙が運んだ所在ロケーション**（[`RelativeLocation::location`]）を読む。
///   `relative_dir` が `None` なら基点直下（`scope_witness` と同じ既存の契約）として基点
///   そのもの。運ばれていれば `location()` の値、運ばれていても組めなかった（`location()` が
///   `None`）なら `None` のまま伝える。
///
///   **例外: Box のサーバーサイド検索で `path_collection` を欠いた応答の項目は、基点へ
///   複製される。** `search_relative_dir` はその応答でも基点直下と同じ `None` を返し、ここ
///   では区別できない。`scope_witness` ではこの曖昧さが結果を変えない（用途が
///   `is_key_at_or_under` だけ）が、書き込み先では変える。`path_collection` を要求して
///   返らないのは Box の想定外応答（`ancestor_folder_ids` の検索では通常載る）なので、
///   producer 側で区別できるようにするまではこの例外を契約として明記する。
/// - **それ以外**（階層パスの FS）は行の `item.path` そのものから親が確実に出せる
///   （Graph / Dropbox のサーバー検索は所在ロケーションを載せないことがあるが、階層パスは
///   `split_child` で親境界パスが求まるので、そちらに頼らずに済む）。[`split_child`] で
///   親の境界パスを切り出し、基点から [`VirtualPath::sibling_from_fs_path`] で正規化する。
pub fn search_hit_parent(current: &VirtualPath, item: &FileItem) -> Option<VirtualPath> {
    let VirtualPath::Search { base, .. } = current else {
        return None;
    };
    if base.is_recycle_bin() {
        return None;
    }
    if matches!(
        **base,
        VirtualPath::GoogleDrive { .. } | VirtualPath::Box { .. } | VirtualPath::PCloud { .. }
    ) {
        return match item.relative_dir.as_ref() {
            None => Some(base.as_ref().clone()),
            Some(rel) => rel.location().cloned(),
        };
    }
    let (parent, _name) = crate::domain::fs_boundary_path::split_child(&item.path);
    if parent.as_os_str().is_empty() {
        return None;
    }
    Some(base.sibling_from_fs_path(&parent))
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

/// 項目ごとに**出所 FS が違いうる**一覧か（#1644 / #1318）。`pinned://` / `sync://` と `tag://{id}`。
///
/// `sync://`（#1508 / #2440）の行は同期クライアントのルート（`C:\Users\x\OneDrive` 等の絶対
/// ローカルパス）で、カレントのセクション疑似 FS では引けない。行ごとに引き直す。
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
            let p = p.to_string_lossy();
            p == crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH
                || p == crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH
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
    identity_key_of(current, &item.name, &item.path)
}

/// [`item_identity_key`] と同じ規則を、`FileItem` を組まずに `(表示名, ロケーション)` から引く。
/// 使い分けの理由は [`canonical_url_of`] を参照。
pub fn identity_key_of(current: &VirtualPath, name: &str, path: &Path) -> Option<String> {
    if matches!(
        current,
        VirtualPath::GoogleDrive { .. } | VirtualPath::Box { .. } | VirtualPath::PCloud { .. }
    ) {
        // `path` は `gdrive://{id}` / `box://{id}`。表示名セグメントを持たないので、
        // `from_string` → `to_canonical_url` の往復で ID だけの正規形に落ちる。合成一覧
        // （検索結果）から来た同じ項目も、この経路で同じ文字列になる。
        return Some(VirtualPath::from_string(&path.to_string_lossy()).to_canonical_url());
    }
    canonical_url_of(current, name, path)
}

/// **ロケーションそのもの**の同一性キー（#1319）。導けないなら `None`。
///
/// 一覧の行ではなく場所が対象のとき——ツリーのノード（#1050 のその場改名）——に使う。
/// 一覧の行と違って「どの一覧に居たか」は要らないが、フラット ID のクラウドだけは
/// 正規 URL が祖先と表示名を連ねた形（`gdrive://root:Drive/abc:報告書`）なので、
/// [`item_identity_key`] と同じく**末尾の ID だけ**へ落とす。
pub fn location_identity_key(location: &VirtualPath) -> Option<String> {
    let flat_id = match location {
        VirtualPath::GoogleDrive { segments } => Some(("gdrive://", segments)),
        VirtualPath::Box { segments } => Some(("box://", segments)),
        VirtualPath::PCloud { segments } => Some(("pcloud://", segments)),
        _ => None,
    };
    if let Some((scheme, segments)) = flat_id {
        let (id, _) = segments.last()?;
        return Some(VirtualPath::from_string(&format!("{scheme}{id}")).to_canonical_url());
    }
    if location.is_shell() || is_section_listing(location) || is_synthetic_listing(location) {
        return None;
    }
    Some(location.to_canonical_url())
}

/// 転送（コピー / 移動）で宛先に生まれた実体の**同一性キー**（#1319）。導けないなら `None`。
///
/// `rel_dir` は階層再現（#1645）で宛先の下へ切ったセグメント列（空 ＝ 宛先直下）。
/// `dest_boundary` はジョブが報告した**実際の生成先**（FS 境界形）で、名前はここから取る
/// ——一意名の解決（`a (2).txt`）はワーカー側で起きるので、投入時には決められない。
///
/// # 宛先がフラット ID のクラウドなら追従しない
///
/// Google Drive / Box の同一性キーは項目自身の不透明 ID で、宛先ディレクトリと名前からは
/// 組めない。ジョブは実 ID を報告するが、ネイティブ転送（同一 FS 内）では合成パスを返す
/// こともある——**取り違えると、実在しないキーへタグが付く**（元のファイルからは消え、
/// どこにも出てこない）。導けないことを `None` で表し、追従させない。
///
/// 実害はほぼ無い。フラット ID の FS **内部**の移動・リネームは ID が変わらない＝キーも
/// 変わらないので、そもそも追従が要らない（P1 が ID をキーに選んだ理由そのもの）。残るのは
/// 「階層パスの FS からフラット ID のクラウドへ移した」場合だけで、出所のキーが残骸として
/// 残る（掃除の対象になる）。
pub fn transferred_identity_key(
    dest_dir: &VirtualPath,
    rel_dir: &[String],
    dest_boundary: &Path,
) -> Option<String> {
    // MEGA（#2536）も組めない: 境界パスの区間はノードハンドルで、`rel_dir` と名前は表示名。
    // 宛先ディレクトリと名前から組むと `/<h>/report.txt` という実在しないキーになる。実績が
    // ハンドルで返る経路——同一 FS 内のネイティブ移動（#2755）と、別の FS からのストリーミング
    // 転送（ジョブが `landed_identity` で引き直す、#2763）——は、タグ追従が
    // [`natively_moved_identity_key`] で組む。
    if matches!(
        dest_dir,
        VirtualPath::GoogleDrive { .. }
            | VirtualPath::Box { .. }
            | VirtualPath::PCloud { .. }
            | VirtualPath::Mega { .. }
    ) {
        return None;
    }
    // 実体を持たない場所へは転送できない。ここへ来るのは想定外だが、`join` で
    // どこも指さないキーを作らないよう入口で落とす（[`item_canonical_url`] と同じ規約）。
    if dest_dir.is_shell() || is_section_listing(dest_dir) || is_synthetic_listing(dest_dir) {
        return None;
    }
    let name = dest_boundary.file_name()?.to_string_lossy().to_string();
    if name.is_empty() {
        return None;
    }
    // 配下を持たない場所（不透明な共有リンク、#1808）へも組めない。`join` が `None` を
    // 返すので、そのまま「導けない」として伝える——ここで無理に組むと、どこも指さないキーへ
    // タグが流れる（上のフラット ID と同じ壊れ方）。
    let mut target = dest_dir.clone();
    for seg in rel_dir {
        target = target.join(seg)?;
    }
    Some(target.join(&name)?.to_canonical_url())
}

/// 同一 FS 内の**ネイティブ移動**で宛先に着いた実体の同一性キー（#2755）。導けないなら `None`。
///
/// MEGA の移動（`m`）はノードのハンドルを変えない。ジョブが報告する実宛先は
/// `/<宛先の連鎖>/<元のハンドル>` で、そのまま一覧の行が導くキー（`identity_key_of`）になる。
/// `rel_dir` は実宛先が連鎖ごと持っているので使わない。
///
/// 別の FS からのストリーミング転送でも、ジョブは実績を書いたノードの `/<連鎖>/<新ハンドル>` で
/// 記録する（`landed_identity`、#2763）ので同じ規則で組める（配下は控えた着地から 1 件ずつ）。
/// `Document` のような 8 文字英数字の名前はハンドルと形で区別できないので、**実績がハンドルで返る
/// 経路かどうかは呼び出し側が決める**こと（出所 FS と宛先 FS の同一性・ジョブの契約）。ここでは
/// 最後の区間がハンドルの形かだけを見る。
///
/// MEGA 以外は [`transferred_identity_key`] に委譲する（挙動不変）。
pub fn natively_moved_identity_key(
    dest_dir: &VirtualPath,
    rel_dir: &[String],
    dest_boundary: &Path,
) -> Option<String> {
    if !matches!(dest_dir, VirtualPath::Mega { .. }) {
        return transferred_identity_key(dest_dir, rel_dir, dest_boundary);
    }
    let tail = dest_boundary
        .to_string_lossy()
        .rsplit(['/', '\\'])
        .find(|seg| !seg.is_empty())?
        .to_string();
    if !looks_like_mega_handle(&tail) {
        return None;
    }
    Some(
        dest_dir
            .sibling_from_fs_path(dest_boundary)
            .to_canonical_url(),
    )
}

/// 境界パスの区間が表示名でなく項目の同一性（ノードハンドル）のロケーションか（MEGA、#2763）。
/// その宛先へ別の FS から運んだ項目は、頂点も配下も新しいハンドルになるので、出所のキーの接頭辞を
/// 差し替えても宛先キーにならない。
pub fn names_by_identity(location: &VirtualPath) -> bool {
    matches!(location, VirtualPath::Mega { .. })
}

/// MEGA のノードハンドルの形（8 文字、ASCII 英数字・`-`・`_`）。
/// `infrastructure/mega_filesystem/path.rs` の `is_handle` と同じ規則（層方向のため複製）。
fn looks_like_mega_handle(text: &str) -> bool {
    text.len() == 8
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// リネーム後の同一性キー（#1319）。導けないなら `None`。
///
/// フラット ID のクラウド（Google Drive / Box）のキーは項目自身の不透明 ID なので、
/// **リネームしても変わらない**。`None` は「導けない」と「変わらない」を兼ねる——呼び出し側は
/// どちらでも付け替えないのが正しい。
pub fn renamed_identity_key(old_key: &str, new_name: &str) -> Option<String> {
    let old = VirtualPath::from_string(old_key);
    // MEGA（#2536）も同じ: キーは**ハンドルの連鎖**で、改名してもノードのハンドルは変わらない。
    // 名前で組むと `/<親>/<新しい名前>` という、どこも指さないキーになる。
    if matches!(
        old,
        VirtualPath::GoogleDrive { .. }
            | VirtualPath::Box { .. }
            | VirtualPath::PCloud { .. }
            | VirtualPath::Mega { .. }
    ) {
        return None;
    }
    Some(old.parent()?.join(new_name)?.to_canonical_url())
}

/// フラット ID のクラウド（Google Drive / Box）へ**作り直して**着地した項目の同一性キー
/// （#2508）。`old_key` がその項目の旧キーでないなら `None`。
///
/// クラウドからよそへ移した項目の戻し（Undo）は、クラウドへ実体を作り直すので ID が変わる。
/// キーは ID そのものなので、名前から組む [`renamed_identity_key`] では導けない——実績が報告した
/// 着地（`actual`。境界形の裸の ID か `gdrive://{id}`）の ID から組む。
///
/// `planned` は記録上の着地（同じく裸の ID か `gdrive://{id}`）で、`old_key` の ID と一致した
/// ときだけその項目の旧キーとみなす。着地の ID が空や区切りを含む（ID ではない）なら `None`。
pub fn relanded_flat_id_key(old_key: &str, planned: &Path, actual: &Path) -> Option<String> {
    let old = VirtualPath::from_string(old_key);
    let scheme = match old {
        VirtualPath::GoogleDrive { .. } => "gdrive://",
        VirtualPath::Box { .. } => "box://",
        VirtualPath::PCloud { .. } => "pcloud://",
        _ => return None,
    };
    let id_of = |p: &Path| {
        let s = p.to_string_lossy().into_owned();
        s.strip_prefix(scheme).map(str::to_string).unwrap_or(s)
    };
    if old.fs_boundary_path().to_string_lossy() != id_of(planned) {
        return None;
    }
    let new_id = id_of(actual);
    if new_id.is_empty() || new_id.contains(['/', '\\']) {
        return None;
    }
    location_identity_key(&VirtualPath::from_string(&format!("{scheme}{new_id}")))
}

/// MEGA へ**作り直して**着地した項目の同一性キー（#2764）。`old_key` がその項目の旧キーでないなら
/// `None`。[`relanded_flat_id_key`] の MEGA 版。
///
/// MEGA から運び出した項目の戻し（Undo）や、ローカルから MEGA への Redo は、実体を書き直すので
/// ノードのハンドルが変わる。キーはハンドルの連鎖なので、旧ハンドルのキーへ戻すと新しい実体には
/// 付かず旧キーが残骸になる。ジョブが報告した実績（`actual`、`/<連鎖>/<新ハンドル>`）から組む。
///
/// `planned` は記録上の着地（`/<連鎖>/<旧ハンドル>`）で、`old_key` の境界パスと一致したときだけ
/// その項目の旧キーとみなす。`actual` の最後の区間がハンドルの形でない（名前の形の合成パス
/// `/<連鎖>/report.txt`＝引き直せなかった着地）なら `None`。ただし `Makefile` のような 8 文字
/// 英数字の名前はハンドルと形で区別できない——実績がハンドルで返る経路（ジョブが `landed_identity`
/// で引き直す。引けなければ `log::error!` を出す）であることは呼び出し側が前提にしている。
pub fn relanded_handle_key(old_key: &str, planned: &Path, actual: &Path) -> Option<String> {
    let old = VirtualPath::from_string(old_key);
    if !matches!(old, VirtualPath::Mega { .. }) || old.fs_boundary_path() != planned {
        return None;
    }
    let tail = actual
        .to_string_lossy()
        .rsplit(['/', '\\'])
        .find(|seg| !seg.is_empty())?
        .to_string();
    if !looks_like_mega_handle(&tail) {
        return None;
    }
    Some(old.sibling_from_fs_path(actual).to_canonical_url())
}

/// `key` が `ancestor` 自身か、その配下か（#1319）。
///
/// フォルダーを動かすと**配下の付与ぜんぶ**が付け替えの対象になる。「整理したらタグが全部
/// 外れた」の主犯はこちらで、1 件ずつの移動より起きやすい。
///
/// 判定に区切りを足すのは、正規 URL がセグメントを `/` で連ねた形（`file:///C:/work/a.txt`）
/// だから。足さずに接頭辞一致にすると `file:///C:/work2` が `file:///C:/work` の配下に見え、
/// 隣のフォルダーのタグまで巻き込む。
pub fn is_key_at_or_under(key: &str, ancestor: &str) -> bool {
    key == ancestor
        || (key.starts_with(ancestor) && key.as_bytes().get(ancestor.len()) == Some(&b'/'))
}

/// `key` の `ancestor` の部分を `new_ancestor` へ差し替える（#1319）。配下でなければ `None`。
///
/// 残りのセグメントはそのまま繋ぐ。正規 URL はセグメント単位でパーセントエンコード済み
/// （`file:///C:/My%20Docs/a.txt`）なので、切って繋いでも符号化が壊れない。
pub fn rebase_identity_key(key: &str, ancestor: &str, new_ancestor: &str) -> Option<String> {
    if !is_key_at_or_under(key, ancestor) {
        return None;
    }
    Some(format!("{new_ancestor}{}", &key[ancestor.len()..]))
}

/// フラット ID のクラウド（Google Drive / Box）で、`item.path` の ID から子パスを組む。
///
/// child を組めない（カレントがそのサービスのパスでない等）ときは `item.path` をそのまま
/// 解釈する。表示名セグメントは落ちるが、ID は保たれるので指す先は変わらない。
fn flat_id_child(current: &VirtualPath, name: &str, path: &Path, scheme: &str) -> VirtualPath {
    let raw = path.to_string_lossy();
    let file_id = raw.strip_prefix(scheme).unwrap_or(&raw);
    let child = if scheme == "gdrive://" {
        current.google_drive_child(file_id, name)
    } else if scheme == "pcloud://" {
        current.pcloud_child(file_id, name)
    } else {
        current.box_child(file_id, name)
    };
    child.unwrap_or_else(|| VirtualPath::from_string(&raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- 場所の限定の「祖先の証人」（#1455）----

    /// 普通の一覧では、証人は項目の所在そのもの。
    #[test]
    fn a_witness_in_a_normal_listing_is_the_item_location() {
        let current = VirtualPath::from_string(r"C:\work");
        let row = item("a.txt", r"C:\work\a.txt");
        assert_eq!(
            scope_witness(&current, &row),
            item_canonical_url(&current, &row)
        );
    }

    /// フラット ID のクラウドを普通に辿っているときは、所在が祖先と表示名を連ねた形になる
    /// ので、そのまま証人になる。
    #[test]
    fn a_witness_on_a_flat_id_cloud_listing_keeps_the_ancestors() {
        let current = VirtualPath::from_string("gdrive://root:Google%20Drive/fld123:報告");
        let row = item("a.txt", "gdrive://abc123");
        let witness = scope_witness(&current, &row).expect("導出できる");
        assert!(
            witness.starts_with(&current.to_canonical_url()),
            "祖先を含んでいない: {witness}"
        );
    }

    /// **フラット ID のクラウドを基点にした検索では、行から祖先を復元できない。**
    ///
    /// `sibling_from_fs_path` が `gdrive://{id}` へ落とすためで、そのまま渡すと場所を
    /// 限定したルールが検索結果でだけ一致しなくなる（通常の一覧では一致するのに）。
    /// そこで**列挙が運んだ所在ロケーション**（#1947）から項目の子を組む。
    #[test]
    fn a_witness_in_a_search_over_a_flat_id_cloud_uses_the_carried_location() {
        let base = VirtualPath::from_string("gdrive://root:Google%20Drive");
        let current = search_over(&base);
        // 走査は `報告` まで降りている。
        let dir = base
            .google_drive_child("fld123", "報告")
            .expect("Google Drive の子");
        let row = located(item("a.txt", "gdrive://abc123"), Some(dir.clone()));

        // 素の所在は祖先を失っている（ここが穴だった）。
        assert_eq!(
            item_canonical_url(&current, &row).as_deref(),
            Some("gdrive://abc123")
        );
        // 証人は運んだ所在の子＝通常閲覧と同じ値。基点より深い限定にも一致する。
        assert_eq!(
            scope_witness(&current, &row),
            item_canonical_url(&dir, &row),
            "通常の一覧で組んだ所在と同じでなければならない"
        );
        assert!(
            is_key_at_or_under(
                &scope_witness(&current, &row).unwrap(),
                &dir.to_canonical_url()
            ),
            "基点より深い限定の配下だと言えること"
        );
    }

    /// 所在そのものが `None` なら**基点直下**。基点から組めば正確になる。
    #[test]
    fn a_witness_without_a_location_is_built_from_the_base() {
        let base = VirtualPath::from_string("gdrive://root:Google%20Drive");
        let current = search_over(&base);
        let row = item("a.txt", "gdrive://abc123");
        assert_eq!(
            scope_witness(&current, &row),
            item_canonical_url(&base, &row)
        );
    }

    /// 所在はあるのにロケーションを**運べなかった** producer では、従来どおり基点で代表する。
    ///
    /// ここで「基点直下」へ倒してはならない——導けなかったことを嘘の所在に化けさせると、
    /// 限定の内側だと誤って言う（過剰付与）。
    #[test]
    fn a_witness_falls_back_to_the_base_when_the_walk_could_not_carry_a_location() {
        let base = VirtualPath::from_string("gdrive://root:Google%20Drive");
        let current = search_over(&base);
        let row = located(item("a.txt", "gdrive://abc123"), None);
        assert_eq!(scope_witness(&current, &row), Some(base.to_canonical_url()));
    }

    /// 階層パスの FS を基点にした検索では、行の所在が完全なので基点へ倒さない。倒すと、
    /// 基点より深いフォルダーを指定したルールが配下の全項目へ広がってしまう。
    #[test]
    fn a_witness_in_a_search_over_a_hierarchical_fs_stays_on_the_item() {
        let current = VirtualPath::Search {
            base: Box::new(VirtualPath::from_string(r"C:\work")),
            query: Box::new(crate::domain::virtual_path::SearchQuery::new("a")),
        };
        let row = item("a.txt", r"C:\work\docs\a.txt");
        assert_eq!(
            scope_witness(&current, &row),
            Some(VirtualPath::from_string(r"C:\work\docs\a.txt").to_canonical_url())
        );
    }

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

    /// 走査が降りた先で見つかった行（#1947）。`location` が `None` なら「所在はあるのに
    /// ロケーションを組めなかった」段を表す。
    ///
    /// セグメントの名前は証人の導出には効かない（組むのはロケーションのほう）。「場所」列に
    /// 出る値と証人が別の材料であることが、ここで区別できる。
    fn located(item: FileItem, location: Option<VirtualPath>) -> FileItem {
        item.with_relative_dir(crate::domain::file_system::RelativeLocation::child(
            None, "報告", '/', location,
        ))
    }

    fn physical(p: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(p))
    }

    /// `base` を基点にした検索結果ロケーション（ペインのカレントと同じ値）。
    fn search_over(base: &VirtualPath) -> VirtualPath {
        VirtualPath::Search {
            base: Box::new(base.clone()),
            query: Box::new(crate::domain::virtual_path::SearchQuery::new("a")),
        }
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

        // 同期フォルダー（#2440）も両方とも真（行は絶対ローカルパスで、行ごとに FS を引く）。
        let synced = physical("sync://");
        assert!(is_synthetic_listing(&synced));
        assert!(is_cross_fs_listing(&synced));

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
            // ホームとピン留めは別扱い（ピンは合成一覧、ホームは子を持たない）。同期フォルダー
            // （#2440）もピンと同じ合成一覧で、行は自身の絶対パスが正規 URL になる。
            if spec.root_path == "pinned://" || spec.root_path == "sync://" {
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
                &physical("sync://"),
                &item("OneDrive", r"C:\Users\x\OneDrive")
            ),
            Some(physical(r"C:\Users\x\OneDrive").to_canonical_url()),
            "同期フォルダーの行は自身の絶対パスが正規 URL（ピンと同じ合成一覧）"
        );
        assert_eq!(
            item_canonical_url(
                &VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string()),
                &item("x", "x")
            ),
            None
        );
    }

    // ===== 移動・リネームへの追従（#1319） =====

    /// 宛先の名前は**実績**から取る。投入時に決められない（一意名の解決 `a (2).txt` は
    /// ワーカー側で起きる）ので、投入した名前で組むと存在しないキーへタグが移る。
    #[test]
    fn a_transferred_key_takes_its_name_from_the_actual_destination() {
        let key = transferred_identity_key(
            &physical(r"C:\dst"),
            &[],
            std::path::Path::new(r"C:\dst\a (2).txt"),
        )
        .expect("導けるはず");
        assert_eq!(key, physical(r"C:\dst\a (2).txt").to_canonical_url());
    }

    /// 階層再現（#1645）の配置を通す。通さないと、**追従だけが黙って平坦化する**
    /// ——別フォルダーの同名ファイル 2 件が 1 つのキーへ集まり、片方のタグが消える。
    #[test]
    fn a_transferred_key_goes_under_the_recreated_hierarchy() {
        let key = transferred_identity_key(
            &physical(r"C:\dst"),
            &["2024".to_string(), "Q1".to_string()],
            std::path::Path::new(r"C:\dst\2024\Q1\a.txt"),
        )
        .expect("導けるはず");
        assert_eq!(key, physical(r"C:\dst\2024\Q1\a.txt").to_canonical_url());
    }

    /// 接続型 FS は境界パス（`/home/alice/a.txt`）と正規 URL（`sftp://host/home/alice/a.txt`）が
    /// 別物。名前だけを実績から取り、キーは**宛先ロケーション**の側から組む。
    #[test]
    fn a_transferred_key_on_a_connection_fs_is_built_from_the_destination_location() {
        let dest = VirtualPath::from_string("sftp://host/home/alice");
        assert!(matches!(dest, VirtualPath::Sftp { .. }), "{dest:?}");
        let key = transferred_identity_key(&dest, &[], std::path::Path::new("/home/alice/a.txt"))
            .expect("導けるはず");
        assert_eq!(
            key,
            dest.join("a.txt")
                .expect("配下を持つ場所")
                .to_canonical_url()
        );
        assert!(key.starts_with("sftp://"), "{key}");
    }

    /// 宛先がフラット ID のクラウドなら追従しない。ID は宛先ディレクトリと名前からは組めず、
    /// 取り違えると実在しないキーへタグが付く（元のファイルからは消える）。
    #[test]
    fn a_flat_id_destination_is_not_followed() {
        let gdrive = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        assert_eq!(
            transferred_identity_key(&gdrive, &[], std::path::Path::new("newid123")),
            None
        );
        let box_dir = VirtualPath::Box {
            segments: vec![("0".into(), "Box".into())],
        };
        assert_eq!(
            transferred_identity_key(&box_dir, &[], std::path::Path::new("99887")),
            None
        );
    }

    /// 合成一覧（`pinned://` / `tag://{id}` / 検索結果）は実体を持たないので宛先にならない。
    #[test]
    fn a_synthetic_listing_is_never_a_transfer_destination() {
        for dest in [
            physical(crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH),
            VirtualPath::from_string("tag://t1"),
            VirtualPath::from_string("search://file:///C:/work?q=a"),
        ] {
            assert_eq!(
                transferred_identity_key(&dest, &[], std::path::Path::new(r"C:\dst\a.txt")),
                None,
                "dest={dest:?}"
            );
        }
    }

    /// **共有リンクを表示中の一覧の行は、行のパスがそのままロケーション**（#1808）。
    ///
    /// 共有リンクには配下が無いので `join` は `None` を返す。ここで無理に組むと、ピン留めと
    /// タグのキーが**どこも指さない「別の共有 URL」**になる（フラット ID のクラウドで
    /// `join(&item.name)` が壊れるのと同じ形）。共有リンク経由の一覧の行は Graph の `webUrl`
    /// ＝解決済みの正規 URL なので、そちらを使えば通常閲覧時と同じキーになる。
    #[test]
    fn a_row_under_a_sharing_link_keeps_its_own_location() {
        let share =
            VirtualPath::from_string("https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd");
        assert!(share.is_opaque_sharing_location(), "{share:?}");
        let row = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports/Q1.xlsx";
        let location = child_location_of(&share, "Q1.xlsx", Path::new(row)).expect("導ける");
        assert_eq!(location, VirtualPath::from_string(row));
        // 共有リンクへ名前を連ねた値になっていないこと。等値比較だけだと期待値の書き換えで
        // 通ってしまうので、判定が外れていることも見る。
        assert!(!location.is_opaque_sharing_location(), "{location:?}");
        // 同じ場所を通常閲覧（解決済み URL のタブ）で見たときと同じキーになる。
        let resolved = VirtualPath::from_string(
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports",
        );
        assert_eq!(
            canonical_url_of(&share, "Q1.xlsx", Path::new(row)),
            canonical_url_of(&resolved, "Q1.xlsx", Path::new(row)),
        );
    }

    /// 宛先が共有リンクなら追従しない（#1808）。配下を持たない場所へは転送先のキーを組めず、
    /// 組むと「別の共有 URL」というどこも指さないキーへタグが流れる（フラット ID のクラウドを
    /// `None` にしているのと同じ理由）。
    #[test]
    fn a_transferred_key_into_a_sharing_link_is_not_derivable() {
        let share =
            VirtualPath::from_string("https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd");
        assert_eq!(
            transferred_identity_key(&share, &[], Path::new("a.txt")),
            None,
        );
        // 途中のセグメント（`rel_dir`）で落ちる形も同じ。
        assert_eq!(
            transferred_identity_key(&share, &["sub".to_string()], Path::new("a.txt")),
            None,
        );
    }

    /// 接続型 FS のフォルダー行を**ロケーション**として取り出すとき、出所のスキームを保つ。
    ///
    /// 項目パスは FS 境界形（`/home/alice/sub`）なので、`from_string` するだけでは `Physical` に
    /// 化ける。境界形は同じなので転送そのものは成功してしまい、**タグの追従だけが
    /// `file:///home/…` という誰も指さないキーへ流れる**（PR #1775 レビュー P2）。
    #[test]
    fn a_connection_fs_row_keeps_its_scheme_as_a_location() {
        let current = VirtualPath::from_string("sftp://host/home/alice");
        let row = child_location_of(&current, "sub", Path::new("/home/alice/sub")).expect("導ける");
        assert!(matches!(row, VirtualPath::Sftp { .. }), "{row:?}");
        // 境界形は素の解釈と同じ（転送の宛先は変わらない＝この差は転送では見えない）。
        assert_eq!(row.fs_boundary_path(), PathBuf::from("/home/alice/sub"));
        assert!(matches!(
            VirtualPath::from_string("/home/alice/sub"),
            VirtualPath::Physical(_)
        ));
        // 宛先ロケーションとして使えば、追従先も `sftp://` のまま。
        let key = transferred_identity_key(&row, &[], Path::new("/home/alice/sub/a.txt"))
            .expect("導ける");
        assert!(key.starts_with("sftp://"), "{key}");
    }

    /// **検索結果の行が、通常閲覧と同じ同一性キーになる**（#1774）。
    ///
    /// 行が持つ `path` は基底 FS の境界パス（`/home/alice/a.txt`）で、その項目自身の正規 URL
    /// ではない。`from_string` するだけだと `file:///%2Fhome%2Falice%2Fa.txt` という
    /// `Physical` になり、**同じファイルなのに閲覧中と検索中でタグの付け先が変わる**。
    #[test]
    fn a_search_row_on_a_connection_fs_matches_the_browsing_key() {
        let dir = VirtualPath::from_string("sftp://host/home/alice");
        let it = item("a.txt", "/home/alice/a.txt");

        let browsing = item_identity_key(&dir, &it).expect("閲覧中の項目");
        let search = item_identity_key(&search_over(&dir), &it).expect("検索結果の項目");
        assert_eq!(search, browsing);
        assert!(search.starts_with("sftp://"), "{search}");
        // 素の解釈はローカルパスに化ける（この差が本 Issue の実体）。
        assert!(matches!(
            VirtualPath::from_string("/home/alice/a.txt"),
            VirtualPath::Physical(_)
        ));
    }

    /// アーカイブ基点も同じ。境界形は書庫内の内部パスで、スキームを持たない。
    #[test]
    fn a_search_row_inside_an_archive_matches_the_browsing_key() {
        let dir = VirtualPath::Archive {
            archive_path: Box::new(physical(r"C:\docs.zip")),
            internal_path: PathBuf::from("sub"),
        };
        let it = item("a.txt", "sub/a.txt");

        let browsing = item_identity_key(&dir, &it).expect("閲覧中の項目");
        let search = item_identity_key(&search_over(&dir), &it).expect("検索結果の項目");
        assert_eq!(search, browsing);
        assert!(search.starts_with("archive://"), "{search}");
    }

    /// 境界形と正規 URL が一致する基点（ローカル・URL 系クラウド・フラット ID・ごみ箱）では
    /// **値が変わらない**。復元を全域関数にしたので、ここが崩れると全基点が巻き添えになる。
    #[test]
    fn a_search_row_on_a_plain_base_keeps_the_item_path() {
        let cases = [
            (physical(r"C:\work"), "a.txt", r"C:\work\sub\a.txt"),
            (
                VirtualPath::from_string("https://www.dropbox.com/home/Work"),
                "a.txt",
                "https://www.dropbox.com/home/Work/Sub/a.txt",
            ),
            (
                VirtualPath::GoogleDrive {
                    segments: vec![("root".into(), "Google Drive".into())],
                },
                "報告書.docx",
                "gdrive://abc123",
            ),
            // ごみ箱を基点にした検索（#1586）。列挙が返す子はシェルの解析名ではなく絶対パス。
            (
                VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".into()),
                "$RXYZ.txt",
                r"C:\$Recycle.Bin\S-1-5-21\$RXYZ.txt",
            ),
        ];
        for (base, name, path) in cases {
            let it = item(name, path);
            let key = item_identity_key(&search_over(&base), &it).expect("検索結果の項目");
            assert_eq!(
                key,
                VirtualPath::from_string(path).to_canonical_url(),
                "base={base:?}"
            );
        }
    }

    /// フラット ID のクラウドのフォルダー行は、表示名ではなく ID で子を組む（従来の規約）。
    #[test]
    fn a_flat_id_row_keeps_addressing_by_id() {
        let current = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        let row =
            child_location_of(&current, "報告書", Path::new("gdrive://abc123")).expect("導ける");
        assert!(matches!(row, VirtualPath::GoogleDrive { .. }), "{row:?}");
        // 境界形は末尾の実 ID。表示名を id の位置へ連結してしまうと API が 404 を返す。
        assert_eq!(row.fs_boundary_path(), PathBuf::from("abc123"));
    }

    /// pCloud も同じ規約（#2534）: 行の `pcloud://{種別接頭辞込みの id}` から子を組み、
    /// 境界形は末尾の id、同一性キーはその id だけ。
    #[test]
    fn a_pcloud_row_keeps_addressing_by_prefixed_id() {
        let current = VirtualPath::PCloud {
            segments: vec![("d0".into(), "pCloud".into())],
        };
        let row =
            child_location_of(&current, "報告書", Path::new("pcloud://d123")).expect("導ける");
        assert!(matches!(row, VirtualPath::PCloud { .. }), "{row:?}");
        assert_eq!(row.fs_boundary_path(), PathBuf::from("d123"));

        let it = item("a.txt", "pcloud://f456");
        assert_eq!(
            item_identity_key(&current, &it).as_deref(),
            Some("pcloud://f456")
        );
        assert_eq!(
            location_identity_key(&row).as_deref(),
            Some("pcloud://d123")
        );
        // リネームでも ID は変わらないのでキーは動かない。
        assert_eq!(renamed_identity_key("pcloud://f456", "new.txt"), None);
        // 作り直して着地した項目は実績の id からキーを組む。
        assert_eq!(
            relanded_flat_id_key("pcloud://f11", Path::new("f11"), Path::new("f22")),
            Some(VirtualPath::from_string("pcloud://f22").to_canonical_url())
        );
    }

    #[test]
    fn a_renamed_key_replaces_the_last_segment() {
        let old = physical(r"C:\work\a.txt").to_canonical_url();
        assert_eq!(
            renamed_identity_key(&old, "b.txt").as_deref(),
            Some(physical(r"C:\work\b.txt").to_canonical_url().as_str())
        );
    }

    /// フラット ID のクラウドはリネームでキーが変わらない。`None` は「導けない」ではなく
    /// 「付け替える必要が無い」を表す（P1 が ID をキーに選んだ理由そのもの）。
    #[test]
    fn renaming_a_flat_id_item_does_not_move_its_key() {
        assert_eq!(
            renamed_identity_key("gdrive://abc123", "新しい名前.docx"),
            None
        );
        assert_eq!(renamed_identity_key("box://99887", "new.docx"), None);
        // MEGA はハンドルの連鎖がキー。改名してもハンドルは変わらない（#2536）。
        assert_eq!(
            renamed_identity_key("mega://alice@example.com/AbCd1234/EfGh5678", "new.docx"),
            None
        );
    }

    /// #2508: フラット ID のクラウドへ作り直して着地した項目は、実績の ID からキーを組む。
    /// 記録上の着地は裸の ID でも `gdrive://{id}` でも同じ項目とみなす。
    #[test]
    fn a_relanded_flat_id_key_is_built_from_the_actual_id() {
        let new_key = VirtualPath::from_string("gdrive://new1").to_canonical_url();
        for planned in ["old1", "gdrive://old1"] {
            assert_eq!(
                relanded_flat_id_key("gdrive://old1", Path::new(planned), Path::new("new1"))
                    .as_deref(),
                Some(new_key.as_str()),
                "{planned}"
            );
        }
        assert_eq!(
            relanded_flat_id_key(
                "gdrive://old1",
                Path::new("old1"),
                Path::new("gdrive://new1")
            )
            .as_deref(),
            Some(new_key.as_str())
        );
        assert_eq!(
            relanded_flat_id_key("box://11", Path::new("11"), Path::new("22")),
            Some(VirtualPath::from_string("box://22").to_canonical_url())
        );
    }

    /// #2764: MEGA へ作り直して着地した項目は、実績の新しいハンドルからキーを組む。
    /// 落ちる条件: 新しいハンドルで組まない。
    #[test]
    fn a_relanded_handle_key_is_built_from_the_actual_handle() {
        assert_eq!(
            relanded_handle_key(
                "mega://me@example.com/DIRA0001/SUBC0003",
                Path::new("/DIRA0001/SUBC0003"),
                Path::new("/DIRA0001/NEWTOP01"),
            ),
            Some(
                VirtualPath::from_string("mega://me@example.com/DIRA0001/NEWTOP01")
                    .to_canonical_url()
            )
        );
    }

    /// #2764: 別の項目・名前の形の着地・MEGA でない旧キーは対象外。
    #[test]
    fn a_relanded_handle_key_needs_the_same_item_and_a_handle_landing() {
        let old = "mega://me@example.com/DIRA0001/SUBC0003";
        assert_eq!(
            relanded_handle_key(
                old,
                Path::new("/DIRA0001/OTHER001"),
                Path::new("/DIRA0001/NEWTOP01")
            ),
            None
        );
        assert_eq!(
            relanded_handle_key(
                old,
                Path::new("/DIRA0001/SUBC0003"),
                Path::new("/DIRA0001/report.txt")
            ),
            None
        );
        for not_mega in [
            "gdrive://old1",
            &VirtualPath::from_string(r"C:\work\a").to_canonical_url(),
        ] {
            assert_eq!(
                relanded_handle_key(
                    not_mega,
                    Path::new("/DIRA0001/SUBC0003"),
                    Path::new("/DIRA0001/NEWTOP01")
                ),
                None,
                "{not_mega}"
            );
        }
    }

    /// #2508: 別の項目（ID が違う）・ID でない着地・パスで組めるキーは対象外。
    #[test]
    fn a_relanded_flat_id_key_needs_the_same_item_and_an_id_landing() {
        assert_eq!(
            relanded_flat_id_key("gdrive://old1", Path::new("other"), Path::new("new1")),
            None
        );
        assert_eq!(
            relanded_flat_id_key("gdrive://old1", Path::new("old1"), Path::new("")),
            None
        );
        assert_eq!(
            relanded_flat_id_key("gdrive://old1", Path::new("old1"), Path::new(r"C:\a.txt")),
            None
        );
        let local = physical(r"C:\work\a.txt").to_canonical_url();
        assert_eq!(
            relanded_flat_id_key(&local, Path::new(r"C:\work\a.txt"), Path::new("new1")),
            None
        );
    }

    /// フォルダーを動かすと**配下の付与ぜんぶ**が付け替えの対象になる。1 件ずつの移動より
    /// 起きやすい経路で、「整理したらタグが全部外れた」の主犯。
    #[test]
    fn descendant_keys_move_with_their_folder() {
        let from = physical(r"C:\work").to_canonical_url();
        let to = physical(r"D:\archive\work").to_canonical_url();
        let child = physical(r"C:\work\docs\a.txt").to_canonical_url();

        assert!(is_key_at_or_under(&child, &from));
        assert_eq!(
            rebase_identity_key(&child, &from, &to).as_deref(),
            Some(
                physical(r"D:\archive\work\docs\a.txt")
                    .to_canonical_url()
                    .as_str()
            )
        );
        // フォルダー自身も対象。
        assert_eq!(
            rebase_identity_key(&from, &from, &to).as_deref(),
            Some(to.as_str())
        );
    }

    /// 区切りを足さずに接頭辞一致で判定すると、名前が伸びただけの**隣のフォルダー**を
    /// 配下と読む。`C:\work2` のタグが `C:\work` の移動で巻き込まれることになる。
    #[test]
    fn a_sibling_with_a_longer_name_is_not_under_the_folder() {
        let from = physical(r"C:\work").to_canonical_url();
        let sibling = physical(r"C:\work2\a.txt").to_canonical_url();
        assert!(
            sibling.starts_with(&from),
            "接頭辞としては一致する: {sibling}"
        );
        assert!(!is_key_at_or_under(&sibling, &from));
        assert_eq!(
            rebase_identity_key(&sibling, &from, &physical(r"D:\x").to_canonical_url()),
            None
        );
    }

    // ---- 検索結果からの複製先（#2261） ----

    /// ローカル基点: 行の境界パスから親を直接切り出す。`relative_dir` が無くても組める。
    #[test]
    fn search_hit_parent_uses_the_rows_own_path_on_a_local_base() {
        let base = physical(r"C:\base");
        let current = search_over(&base);
        let row = item("a.txt", r"C:\base\sub\a.txt");
        assert_eq!(
            search_hit_parent(&current, &row),
            Some(physical(r"C:\base\sub"))
        );
    }

    /// SFTP 基点: 階層パスなので親は行の境界パスから求まる。
    #[test]
    fn search_hit_parent_uses_the_rows_own_path_on_an_sftp_base() {
        let base = VirtualPath::Sftp {
            host: "example.com".into(),
            port: 22,
            user: "alice".into(),
            path: "/home/alice".into(),
        };
        let current = search_over(&base);
        let row = item("a.txt", "/home/alice/sub/a.txt");
        assert_eq!(
            search_hit_parent(&current, &row),
            Some(VirtualPath::Sftp {
                host: "example.com".into(),
                port: 22,
                user: "alice".into(),
                path: "/home/alice/sub".into(),
            })
        );
    }

    /// Google Drive 基点で所在ロケーションが運ばれていれば、それが複製先になる。
    #[test]
    fn search_hit_parent_uses_the_carried_location_on_a_flat_id_base() {
        let base = VirtualPath::from_string("gdrive://root:Google%20Drive");
        let current = search_over(&base);
        let dir = base
            .google_drive_child("fld123", "報告")
            .expect("Google Drive の子");
        let row = located(item("a.txt", "gdrive://abc123"), Some(dir.clone()));
        assert_eq!(search_hit_parent(&current, &row), Some(dir));
    }

    /// Google Drive 基点で `relative_dir` が `None`（＝基点直下）なら、複製先は基点そのもの。
    #[test]
    fn search_hit_parent_falls_back_to_the_base_when_relative_dir_is_absent() {
        let base = VirtualPath::from_string("gdrive://root:Google%20Drive");
        let current = search_over(&base);
        let row = item("a.txt", "gdrive://abc123");
        assert_eq!(search_hit_parent(&current, &row), Some(base));
    }

    /// Google Drive 基点で所在は運ばれているが `location()` が組めていなければ `None`。
    #[test]
    fn search_hit_parent_is_none_when_the_carried_location_is_missing() {
        let base = VirtualPath::from_string("gdrive://root:Google%20Drive");
        let current = search_over(&base);
        let row = located(item("a.txt", "gdrive://abc123"), None);
        assert_eq!(search_hit_parent(&current, &row), None);
    }

    /// ごみ箱を基点にした検索では複製先を組まない。
    #[test]
    fn search_hit_parent_is_none_over_the_recycle_bin() {
        let base =
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string());
        let current = search_over(&base);
        let row = item("a.txt", r"C:\$Recycle.Bin\S-1-5-21\$Ra.txt");
        assert_eq!(search_hit_parent(&current, &row), None);
    }

    /// 検索結果でないカレントでは `None`。
    #[test]
    fn search_hit_parent_is_none_outside_a_search_view() {
        let current = physical(r"C:\work");
        let row = item("a.txt", r"C:\work\a.txt");
        assert_eq!(search_hit_parent(&current, &row), None);
    }

    // ---- 行の境界パスからのロケーション（#2434）----

    #[test]
    fn row_location_keeps_sftp_scheme_host_and_port() {
        let current = VirtualPath::from_string("sftp://alice@host:22/home/alice");
        let loc = row_location_of(&current, Path::new("/home/alice/a.txt"));
        assert!(matches!(loc, VirtualPath::Sftp { .. }), "{loc:?}");
        assert_eq!(
            loc.to_canonical_url(),
            VirtualPath::from_string("sftp://alice@host:22/home/alice/a.txt").to_canonical_url()
        );
    }

    /// Seafile のルート直下の行は表示名（ライブラリ名）が境界パスの区間（repo_id）と違う
    /// （#2537）。同一性キーは行の境界パスから組み、同名ライブラリを同じキーに畳まない。
    #[test]
    fn child_location_of_seafile_library_uses_the_row_path_not_the_name() {
        let root = VirtualPath::from_string("seafilehttp://tester@example.com@127.0.0.1:8000/");
        let a = child_location_of(
            &root,
            "probe-lib",
            Path::new("/92d6b725-ac7d-4183-ab14-715cd3f882cd"),
        )
        .expect("Seafile の行は所在を持つ");
        let b = child_location_of(
            &root,
            "probe-lib",
            Path::new("/f49b15df-fa2a-48fb-8a88-c16fc2134248"),
        )
        .expect("Seafile の行は所在を持つ");
        assert_eq!(
            a.to_canonical_url(),
            "seafilehttp://tester@example.com@127.0.0.1:8000/92d6b725-ac7d-4183-ab14-715cd3f882cd"
        );
        assert_ne!(a.to_canonical_url(), b.to_canonical_url());
    }

    /// MEGA へ転送した項目の追従キーは組めない（宛先の区間はハンドルで、名前から合成すると
    /// 実在しないキーへタグが流れる, #2536）。
    #[test]
    fn transferred_identity_key_into_mega_is_not_derived() {
        let dest = VirtualPath::from_string("mega://alice@example.com/AbCd1234");
        assert_eq!(
            transferred_identity_key(&dest, &[], Path::new("/AbCd1234/report.txt")),
            None
        );
        assert_eq!(
            transferred_identity_key(
                &dest,
                &["sub".to_string()],
                Path::new("/AbCd1234/sub/report.txt")
            ),
            None
        );
    }

    /// ネイティブ移動の実宛先（`/<連鎖>/<元のハンドル>`）は、一覧の行が導くキーと一致する（#2755）。
    #[test]
    fn natively_moved_identity_key_into_mega_uses_the_landed_chain() {
        let dest = VirtualPath::from_string("mega://alice@example.com/DIRB0002");
        let expected = identity_key_of(&dest, "a.txt", Path::new("/DIRB0002/FILE0001"))
            .expect("行のキーは導ける");
        let key = natively_moved_identity_key(&dest, &[], Path::new("/DIRB0002/FILE0001"));
        assert_eq!(key.as_deref(), Some(expected.as_str()));
        assert_eq!(
            natively_moved_identity_key(
                &dest,
                &["sub".to_string()],
                Path::new("/DIRB0002/FILE0001")
            ),
            Some(expected)
        );
    }

    /// 最後の区間が名前の形（ストリーミングの合成パス）なら組まない（#2755）。
    #[test]
    fn natively_moved_identity_key_rejects_a_name_shaped_tail() {
        let dest = VirtualPath::from_string("mega://alice@example.com/DIRB0002");
        assert_eq!(
            natively_moved_identity_key(&dest, &[], Path::new("/DIRB0002/report.txt")),
            None
        );
    }

    /// MEGA 以外は [`transferred_identity_key`] と同じ（#2755）。
    #[test]
    fn natively_moved_identity_key_defers_to_the_transfer_rule_outside_mega() {
        let dest = physical(r"C:\dst");
        let boundary = Path::new(r"C:\dst\a.txt");
        assert!(transferred_identity_key(&dest, &[], boundary).is_some());
        assert_eq!(
            natively_moved_identity_key(&dest, &[], boundary),
            transferred_identity_key(&dest, &[], boundary)
        );
        let rel = ["sub".to_string()];
        let nested = Path::new(r"C:\dst\sub\a.txt");
        assert_eq!(
            natively_moved_identity_key(&dest, &rel, nested),
            transferred_identity_key(&dest, &rel, nested)
        );
    }

    /// MEGA は**全階層で**表示名が境界パスの区間（ノードハンドル）と違う。名前で join すると
    /// 同名のノードが同じ同一性キーに畳まれ、ハンドルでない区間も組んでしまう（#2536）。
    #[test]
    fn child_location_of_mega_uses_the_row_path_not_the_name() {
        let root = VirtualPath::from_string("mega://alice@example.com/");
        let a = child_location_of(&root, "report.txt", Path::new("/AbCd1234"))
            .expect("MEGA の行は所在を持つ");
        let b = child_location_of(&root, "report.txt", Path::new("/EfGh5678"))
            .expect("MEGA の行は所在を持つ");
        assert_eq!(a.to_canonical_url(), "mega://alice@example.com/AbCd1234");
        assert_ne!(a.to_canonical_url(), b.to_canonical_url());

        // 深い階層でも同じ（Seafile はルート直下だけだった）。
        let dir = VirtualPath::from_string("mega://alice@example.com/AbCd1234");
        let c = child_location_of(&dir, "report.txt", Path::new("/AbCd1234/IjKl9012"))
            .expect("MEGA の行は所在を持つ");
        assert_eq!(
            c.to_canonical_url(),
            "mega://alice@example.com/AbCd1234/IjKl9012"
        );
    }

    #[test]
    fn row_location_keeps_s3_endpoint_and_access_key() {
        let current = VirtualPath::from_string("s3://AKIA@s3.example.com:443/my-bucket/dir");
        let loc = row_location_of(&current, Path::new("/my-bucket/dir/a.txt"));
        assert!(matches!(loc, VirtualPath::S3 { .. }), "{loc:?}");
        assert_eq!(
            loc.to_canonical_url(),
            VirtualPath::from_string("s3://AKIA@s3.example.com:443/my-bucket/dir/a.txt")
                .to_canonical_url()
        );
    }

    #[test]
    fn row_location_in_an_archive_keeps_the_archive_path() {
        let current = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\a.zip"))),
            internal_path: PathBuf::from("sub"),
        };
        assert_eq!(
            row_location_of(&current, Path::new("sub/f.txt")),
            VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\a.zip"))),
                internal_path: PathBuf::from("sub/f.txt"),
            }
        );
    }

    #[test]
    fn row_location_in_a_search_is_rebuilt_from_the_base() {
        let base = VirtualPath::from_string("sftp://alice@host:22/home/alice");
        let current = search_over(&base);
        let loc = row_location_of(&current, Path::new("/home/alice/x/a.txt"));
        assert!(matches!(loc, VirtualPath::Sftp { .. }), "{loc:?}");
        assert_eq!(
            loc,
            base.sibling_from_fs_path(Path::new("/home/alice/x/a.txt"))
        );
    }

    /// `from_string` に落ちる場所では値が従来と同一（退行の見張り）。
    #[test]
    fn row_location_is_unchanged_where_the_boundary_form_is_canonical() {
        let cases: &[(VirtualPath, &str)] = &[
            (VirtualPath::from_string(r"C:\a"), r"C:\a\b.txt"),
            (VirtualPath::from_string(r"C:\a"), r"\\?\C:\a\b.txt"),
            (
                VirtualPath::from_string("https://contoso-my.sharepoint.com/personal/u/Documents"),
                "https://contoso-my.sharepoint.com/personal/u/Documents/r.xlsx",
            ),
            (
                VirtualPath::from_string("gdrive://root:Google%20Drive/fld123:報告"),
                "gdrive://abc123",
            ),
            (
                VirtualPath::Shell(
                    crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
                ),
                r"C:\$Recycle.Bin\S-1-5-21\$Ra.txt",
            ),
            (physical("pinned://"), r"C:\work\a.txt"),
        ];
        for (current, path) in cases {
            assert_eq!(
                row_location_of(current, Path::new(path)),
                VirtualPath::from_string(path),
                "{current:?} / {path}"
            );
        }
    }
}
