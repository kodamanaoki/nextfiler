//! FS 境界のディレクトリパスへ子の名前を連結する規約（#1079）。
//!
//! [`VirtualPath::fs_boundary_path()`] が返すディレクトリパスは 2 種類しかない:
//!
//! - **ローカル物理パス**（`C:\dir` / UNC `\\server\share`）— 区切りは OS の `\`。
//! - **それ以外はすべて `/` 区切りの文字列** — SharePoint / OneDrive / Dropbox の URL、
//!   SFTP / FTP / WebDAV のサーバー絶対パス（`/dav/docs`）、`gdrive://` / `box://` の ID チェーン。
//!
//! ここへ [`Path::join`] を使うと Windows では後者にも `\` が挿さり、FS 境界の規約
//! （#963 / #970）を破る。実際に SharePoint へ次が渡っていた（#1079）:
//!
//! ```text
//! [SharePoint::parse_drive_path] input path: ".../Shared%20Documents/Folder1\New File"
//! ```
//!
//! SharePoint の変換関数は区切りを `/` へ均すので結果的に通っていたが、区切りを均さない FS
//! では壊れる。組み立て側で規約を守るのが [`join_child`]、渡された側で規約違反を鳴らすのが
//! [`infrastructure::fs_boundary`] で、対になっている。
//!
//! # 割り戻しも同じ規則で（#1804）
//!
//! 組み立てた綴りを「親 + 名前」へ割り戻す側（Graph の `create_dir`）は [`split_child`] を使う。
//! `Path::file_name()` / `Path::parent()` で割ると、https:// URL が持ちうる**クエリ**
//! （`?role=personal`・共有リンクの `?e=…`）が名前へ混ざり、親からは落ちる。連結と分解を
//! 同じ規則の対にしておかないと、片方だけ直したときにもう片方が壊れる。
//!
//! [`VirtualPath::fs_boundary_path()`]: crate::domain::virtual_path::VirtualPath::fs_boundary_path
//! [`infrastructure::fs_boundary`]: crate::infrastructure::fs_boundary

use crate::domain::virtual_path::split_https_url_query;
use std::path::{Path, PathBuf};

/// FS 境界パスが https:// URL のクラウド（SharePoint / OneDrive / Dropbox）か（#1804）。
///
/// **クエリを持ちうるのはこの形だけ**。`fs_boundary_path()` が返す残りは、SFTP / FTP /
/// WebDAV / S3 のサーバー絶対パス（`/dav/docs`）・Google Drive / Box の ID チェーン
/// （`gdrive://root/0B1a`）・ローカル物理パスで、いずれも `https://` では始まらない。
///
/// 判別を**綴りの形**で行うのが要点で、「`?` があるか」では決められない——サーバー絶対パスの
/// セグメントは**復号済みの実名**なので、そこでの `?` は名前の一文字（`Report?.txt`）であって
/// クエリ境界ではない。`VirtualPath` の 3 バリアントで割り方を分けるのと同じ discrimination
/// を、境界パスでは 1 本の文字列に対して行う（#1795）。
fn is_https_url(s: &str) -> bool {
    s.starts_with("https://")
}

/// この境界パスを割ったセグメントが**復号済みの実名**か（#2030）。
///
/// 真になるのはローカル物理パスと、サーバー絶対パス（SFTP / FTP / WebDAV / S3 の
/// `/dav/docs`）。偽になるのは https:// URL のクラウド（SharePoint / OneDrive / Dropbox）で、
/// あちらの綴りは [`build_sharepoint_url`] / `build_graph_url` が**パーセントエンコード**した
/// もの——`Photo Album` は `Photo%20Album`、`資料.txt` は `%E8%B3%87%E6%96%99.txt` になる
/// （デコードした表示用の綴りは [`VirtualPath::address_bar_path`] が別に持つ）。
///
/// **エンコードされた綴りを実名として受け取る側へ渡すと、その名前で作られる。** Graph の
/// `create_dir` は受け取った名前を JSON body へそのまま載せるので、`Photo%20Album` という
/// `%` を含む別のフォルダーができ、しかも API は成功を返す。
///
/// **フラット id のクラウド（Google Drive / Box）はここでは偽にならない**——境界形が
/// 末尾の id 単体（`VirtualPath::to_path_buf`）で、そもそも親子に包含関係が無いため、
/// 綴りを割ろうとした側が先に失敗する。ここが見るのは「割れてしまうが中身が実名でない」形。
///
/// [`build_sharepoint_url`]: crate::domain::virtual_path::parser::UrlParser::build_sharepoint_url
/// [`VirtualPath::address_bar_path`]: crate::domain::virtual_path::VirtualPath::address_bar_path
pub fn has_plain_name_segments(path: &Path) -> bool {
    !is_https_url(&path.to_string_lossy())
}

/// FS 境界のディレクトリ `dir` の直下に名前 `name` を持つパスを組み立てる。
///
/// ローカル物理パス（Windows で [`Path::is_absolute`] が真＝ドライブ文字か UNC の
/// プレフィックスを持つ）だけ [`Path::join`] を使い、それ以外は `/` で連結する。
/// `/dav/docs` のようなサーバー絶対パスは Windows では**プレフィックスが無いので
/// `is_absolute()` が偽**になり、意図どおり `/` 側へ落ちる。
///
/// # クエリの後ろへ足さない（#1804）
///
/// OneDrive / SharePoint の境界パスは**クエリを持ちうる**（`?role=personal`・共有リンクの
/// `?e=…`）。素で末尾へ足すと `…/My%20Work?role=personal/NewFolder` になり、読む側
/// （`url::Url::path_segments()`）から見ると `role=personal/NewFolder` がまるごとクエリの値
/// なので**子が消える**——存在確認が宛先フォルダー自身を見る（copy / move の上書き可否 #1102）、
/// 一意名解決が常に「既にある」と答える（[`resolve_unique_name`] は上限の無いループ）。
/// クエリは場所の接尾辞なので、子は**本体の末尾**へ足してクエリを付け直す。
///
/// 分解する側は [`split_child`]。**対で使うこと**——連結だけ直すと、壊れた綴りから
/// `Path::file_name()` / `Path::parent()` で偶然正しく読めていた側が壊れる（#1772 / #1757 と同型）。
///
/// ただし**ここへクエリが届く入口は限られる**。ペインの現在パスはナビゲーションのたびに
/// `PathResolver::normalize()` を通り、非トークンのクエリはそこで落ちる（#1795 の意図した
/// 非対称）。届くのは共有リンク（トークンは保持される）とタブ復元（`left_tabs` は
/// `from_string` だけで normalize を通さない）の 2 経路。ここで定めるのは「境界の綴りとして
/// 正しい形」だけで、**その綴りが解決可能なロケーションかは別の話**——共有リンクの配下は
/// 綴りが正しくても解決できない。ロケーションとしての子はドメイン側の [`VirtualPath::join`]
/// が `None` を返して作らせない（#1808）。ここへ共有リンクが来るのは、それを通らない経路
/// （カレント自身を境界パスとして渡す `create_dir` など）で、その先は FS が失敗を返す。
///
/// [`VirtualPath::join`]: crate::domain::virtual_path::VirtualPath::join
///
/// [`resolve_unique_name`]: crate::application::unique_name::resolve_unique_name
pub fn join_child(dir: &Path, name: &str) -> PathBuf {
    if dir.is_absolute() {
        return dir.join(name);
    }
    let s = dir.to_string_lossy();
    if is_https_url(&s) {
        let (body, query) = split_https_url_query(&s);
        return PathBuf::from(format!("{}/{}{}", body.trim_end_matches('/'), name, query));
    }
    PathBuf::from(format!("{}/{}", s.trim_end_matches('/'), name))
}

/// [`join_child`] の逆。FS 境界パスを **(親ディレクトリ, 最終セグメントの名前)** へ割る（#1804）。
///
/// https:// URL はクエリを本体から外してから最終セグメントを取り、**クエリは親へ戻す**。
/// 親に戻すのは、クエリが「その場所を指すための接尾辞」だから——共有リンクはトークンをクエリに
/// 持ち、落とすと親が解決できなくなる（#1793 / #1795）。それ以外（ローカル物理パス・サーバー
/// 絶対パス・ID チェーン）は [`Path::parent`] / [`Path::file_name`] のまま。
///
/// 名前も親も取れない綴り（ルート自身など）では、それぞれ空を返す——`file_name()` を
/// `unwrap_or_default()` していた従来の呼び出し側と同じ扱い。
pub fn split_child(path: &Path) -> (PathBuf, String) {
    let s = path.to_string_lossy();
    if is_https_url(&s) {
        let (body, query) = split_https_url_query(&s);
        // ホストより後ろで割る。`https://host` のようにパスを持たない URL は「最終セグメント」を
        // 持たない＝ホスト名を名前として切り出してはいけないので、両方空を返す。
        let rest = body
            .trim_end_matches('/')
            .strip_prefix("https://")
            .unwrap_or_default();
        return match rest.rsplit_once('/') {
            Some((parent, name)) if !parent.is_empty() && !name.is_empty() => (
                PathBuf::from(format!("https://{parent}{query}")),
                name.to_string(),
            ),
            _ => (PathBuf::new(), String::new()),
        };
    }
    (
        path.parent().unwrap_or_else(|| Path::new("")).to_path_buf(),
        path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string(),
    )
}

/// `name` が [`join_child`] に渡してよい「1 セグメントの実名」か。
///
/// [`join_child`] は渡された綴りをそのまま連結するだけなので、**`dir` の直下を指す保証は
/// 呼び出し側にある**。ユーザーが打った名前をそのまま渡す経路（#868 の分割・結合の出力名）は、
/// 先にこれで弾く。素通しすると `..\important` や `C:\Windows\x` がカレント外を指し、
/// 「同じフォルダーに同名が無いか」を先に確かめていても検出できないまま、書き込みが既存の
/// ファイルを切り詰める。
///
/// 弾くもの:
///
/// - 空、`.`、`..` — 名前ではなくフォルダーそのものを指す
/// - 区切り（`/` `\`）を含む — どの FS でもパスの階層を跨ぐ
/// - `:` を含む — Windows ではドライブ指定（`C:x` はそのドライブのカレント基準）と代替
///   データストリーム（`report.pdf:x`）の両方になる。パスを合成する FS のどれでも実名に
///   使えない文字なので、一律で弾いて構わない
pub fn is_plain_child_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', ':'])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// セグメントが実名でないのは https:// URL のクラウドだけ（#2030）。
    ///
    /// 落ちる条件: サーバー絶対パス（SFTP / FTP / WebDAV / S3）まで巻き込む——あちらの
    /// セグメントは復号済みの実名なので、巻き込むとそれらの FS で戻せるはずの Undo が
    /// 失われる。逆に URL 型を通すと、`Photo%20Album` が実名として宛先へ渡る。
    #[test]
    fn only_https_clouds_lack_plain_name_segments() {
        assert!(has_plain_name_segments(Path::new("C:\\proj\\img")));
        assert!(has_plain_name_segments(Path::new("/dav/docs")));
        assert!(has_plain_name_segments(Path::new("/bucket/key")));
        // フラット id は「割れない」側で弾かれる（ここでは真のまま）。
        assert!(has_plain_name_segments(Path::new("0B1a2b3c")));
        assert!(!has_plain_name_segments(Path::new(
            "https://tenant.sharepoint.com/sites/Team/Shared%20Documents"
        )));
    }

    /// ローカル物理パスは OS 区切り（`\`）で連結する。
    #[test]
    fn local_physical_path_uses_os_separator() {
        assert_eq!(
            join_child(Path::new("C:\\dir"), "New File"),
            PathBuf::from("C:\\dir\\New File")
        );
    }

    /// UNC 共有もローカル物理パス扱い（プレフィックスを持つので `is_absolute()`）。
    #[test]
    fn unc_share_uses_os_separator() {
        assert_eq!(
            join_child(Path::new("\\\\server\\share\\dir"), "New File"),
            PathBuf::from("\\\\server\\share\\dir\\New File")
        );
    }

    /// SharePoint / OneDrive / Dropbox の URL はスラッシュ連結（#1079 の実害箇所）。
    #[test]
    fn https_url_uses_slash() {
        assert_eq!(
            join_child(
                Path::new("https://example.sharepoint.com/Shared%20Documents/Folder1"),
                "New File"
            ),
            PathBuf::from("https://example.sharepoint.com/Shared%20Documents/Folder1/New File")
        );
    }

    /// SFTP / FTP / WebDAV のサーバー絶対パスもスラッシュ連結（#963 の規約）。
    /// Windows では `/dav/docs` は `is_absolute()` が偽である点に依存している。
    #[test]
    fn server_absolute_path_uses_slash() {
        assert!(
            !Path::new("/dav/docs").is_absolute(),
            "Windows ではプレフィックスの無いパスは is_absolute() が偽であることに依存している"
        );
        assert_eq!(
            join_child(Path::new("/dav/docs"), "New File"),
            PathBuf::from("/dav/docs/New File")
        );
    }

    /// ID チェーン系（Google Drive / Box）もスラッシュ連結。
    #[test]
    fn id_chain_scheme_uses_slash() {
        assert_eq!(
            join_child(Path::new("gdrive://root/0B1a"), "New File"),
            PathBuf::from("gdrive://root/0B1a/New File")
        );
    }

    /// カレント外を指し得る綴りは「1 セグメントの実名」ではない（#868 レビュー P1）。
    /// ここが緩むと、同じフォルダーの衝突検査を素通りして別の場所の既存ファイルを潰す。
    #[test]
    fn names_that_can_escape_the_directory_are_not_plain_child_names() {
        for name in [
            "",
            ".",
            "..",
            "..\\important",
            "../important",
            "sub/child.txt",
            "sub\\child.txt",
            // ドライブ指定（絶対・ドライブ相対の両方）。
            "C:\\Windows\\x",
            "C:x",
            // 代替データストリーム。
            "report.pdf:evil",
        ] {
            assert!(!is_plain_child_name(name), "弾けていない: {name:?}");
        }
    }

    /// 普通の名前は通す（弾きすぎない）。
    #[test]
    fn ordinary_names_are_plain_child_names() {
        for name in [
            "report.pdf",
            "report.pdf.001",
            "dotted.name.tar.gz",
            "日本語 の 名前.txt",
            // 先頭のドットや連続ドットは名前として正当（`.` `..` そのものだけが特別）。
            ".gitignore",
            "...three",
        ] {
            assert!(is_plain_child_name(name), "弾いてしまった: {name:?}");
        }
    }

    /// 末尾スラッシュがあっても二重にしない。
    #[test]
    fn trailing_slash_is_not_doubled() {
        assert_eq!(
            join_child(Path::new("https://example.com/docs/"), "a.txt"),
            PathBuf::from("https://example.com/docs/a.txt")
        );
    }

    /// https:// URL の**クエリの後ろへ子を足さない**（#1804）。
    ///
    /// 素で末尾へ足すと、読む側（`url::Url::path_segments()`）から見て子がまるごとクエリの値に
    /// なり消える。ここが戻ると copy / move の存在確認は宛先フォルダー自身を見て、新規作成の
    /// 一意名解決は「常に既にある」と答える（上限の無いループ）。
    #[test]
    fn https_url_child_goes_before_the_query() {
        // OneDrive 個人用サイト（`?role=personal`）。
        assert_eq!(
            join_child(
                Path::new(
                    "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal"
                ),
                "NewFolder"
            ),
            PathBuf::from(
                "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work/NewFolder?role=personal"
            )
        );
        // SharePoint の共有リンク（トークンがクエリにある）。
        assert_eq!(
            join_child(
                Path::new("https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd"),
                "a.txt"
            ),
            PathBuf::from("https://contoso.sharepoint.com/:f:/s/Team/Ec12345/a.txt?e=abcd")
        );
    }

    /// **https:// 以外の境界パスでは `?` は名前の一文字**（#1804 の直しの罠）。
    ///
    /// SFTP / FTP / WebDAV / S3 の境界パスはセグメントが**復号済み**なので、`?` をクエリ境界と
    /// 読んで割ると実名が壊れる。ディレクトリ側・子側のどちらに `?` があっても素通しすること。
    #[test]
    fn question_mark_is_a_name_character_outside_https_urls() {
        // ディレクトリ名に `?` を含むサーバー絶対パス（SFTP / FTP / WebDAV）。
        assert_eq!(
            join_child(Path::new("/home/alice/Q?A"), "note.txt"),
            PathBuf::from("/home/alice/Q?A/note.txt")
        );
        // S3 の `/バケット/キー`。
        assert_eq!(
            join_child(Path::new("/bucket/a?b"), "c.txt"),
            PathBuf::from("/bucket/a?b/c.txt")
        );
        // 子の名前に `?` を含む場合も、そのまま 1 セグメントとして足す。
        assert_eq!(
            join_child(Path::new("/dav/docs"), "Report?.txt"),
            PathBuf::from("/dav/docs/Report?.txt")
        );
        // ID チェーン（`gdrive://` は https:// ではない）。
        assert_eq!(
            join_child(Path::new("gdrive://root/0B1a?x"), "child"),
            PathBuf::from("gdrive://root/0B1a?x/child")
        );
    }

    /// [`split_child`] は [`join_child`] の逆——**全系統で往復する**（#1804）。
    ///
    /// 連結と分解が同じ規則を通っていることをここで固定する。片方だけ直すと、壊れた綴りから
    /// 偶然正しく読めていた側が壊れる（#1772 / #1757 と同型）ので、対で守る。
    #[test]
    fn split_child_is_the_inverse_of_join_child() {
        for (dir, name) in [
            // https:// URL（クエリ無し / OneDrive のクエリ / 共有リンクのトークン）。
            (
                "https://example.sharepoint.com/Shared%20Documents/F1",
                "New File",
            ),
            (
                "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal",
                "NewFolder",
            ),
            (
                "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
                "a.txt",
            ),
            // サーバー絶対パス・ID チェーン・ローカル物理パス・UNC。
            ("/home/alice/Q?A", "note.txt"),
            ("/bucket/key", "c.txt"),
            ("gdrive://root/0B1a", "child"),
            ("C:\\dir", "New File"),
            ("\\\\server\\share\\dir", "New File"),
        ] {
            let joined = join_child(Path::new(dir), name);
            assert_eq!(
                split_child(&joined),
                (PathBuf::from(dir), name.to_string()),
                "往復しない: {dir:?} + {name:?} → {joined:?}"
            );
        }
    }

    /// パスを持たない https:// URL からは名前を切り出さない（#1804）。
    ///
    /// `https://onedrive.live.com` の最終セグメントはホスト名であって項目名ではない。`Path` で
    /// 割ると名前が `onedrive.live.com`・親が `https:` という無意味な組になるので、無いことを
    /// 空で返す（呼び出し側は従来から `unwrap_or_default()` 相当で受けている）。
    #[test]
    fn split_child_of_a_host_only_url_yields_nothing() {
        for url in [
            "https://onedrive.live.com",
            "https://onedrive.live.com/",
            "https://contoso-my.sharepoint.com?role=personal",
        ] {
            assert_eq!(
                split_child(Path::new(url)),
                (PathBuf::new(), String::new()),
                "ホストを名前として切り出している: {url:?}"
            );
        }
    }
}
