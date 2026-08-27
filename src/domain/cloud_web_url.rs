//! クラウド／リモート FS の項目を、ブラウザーや外部アプリへ渡せる Web URL に変換する
//! （#858 / #1030）。
//!
//! ID ベースのクラウド（Google Drive / Box）の項目パスは `gdrive://{id}` / `box://{id}`、
//! WebDAV は「サーバー上の絶対パス」という内部表現で、そのままではブラウザーに渡せない。
//! URL の形は「サービスごとに 1 か所だけが知っている」状態を保ちたいため、
//! クリップボードへのパスコピー（`presentation` の `path_text`、#863）と実行時の外部オープン
//! （`infrastructure` の各 FS、#858 / #1030）の共通の置き場として domain に置く。
//! API 往復を伴わない純関数のみを扱う。
//!
//! **材料（引数）を揃えられるかは経路によって違う。** 実行経路は 1 往復を払えるのでサーバーに
//! 種別を訊いてから呼べるが、パスコピーは UI スレッドの同期処理で往復を持てない（#1859）。
//! そこで**列挙のときに一緒に運ぶ**——`FileItem` の
//! [`subkind`](crate::domain::file_system::ItemSubkind) が `FileType` の 2 値からこぼれる種別を
//! 持ち、[`BoxItemKind::from_item`] がそれを URL の経路へ写す（#1873）。ここに置く関数は
//! **どの経路からも同じ精度で呼べる**ようになっており、`is_dir` だけで丸める入口は持たない。

use super::file_system::ItemSubkind;

/// Google Drive の項目 ID からブラウザーで開ける URL を作る。
///
/// `open?id=` はファイル・フォルダーのどちらでも Google 側が適切なビューへ振り分けるため、
/// 種別を知らなくてよい。ルート（`root`）と ID 不明のときは ID を持たないマイドライブ
/// なので固定 URL。
pub fn google_drive_web_url(file_id: &str) -> String {
    if file_id.is_empty() || file_id == "root" {
        "https://drive.google.com/drive/my-drive".to_string()
    } else {
        format!("https://drive.google.com/open?id={}", file_id)
    }
}

/// Box Web の URL 経路を決める項目の種別（#1859）。
///
/// **`is_dir: bool` では足りない。** Box の一覧には `web_link`（ブックマーク）も並び、
/// [`BoxEntry::to_file_item`](crate::infrastructure::box_filesystem::models::BoxEntry::to_file_item)
/// は folder 以外を `File` として通すので、2 値で受けるとブックマークが `/file/{id}` に化ける。
/// 3 値で受けて**呼び出し側に種別を答えさせる**（`ItemKind::delete_query` と同じ方針で、
/// 族を足したときにワイルドカードが既定を答えてしまう形を避ける）。呼び出し側が持つ材料
/// （`is_dir` と [`ItemSubkind`]）からの写像は [`from_item`](Self::from_item) が唯一の場所。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BoxItemKind {
    File,
    Folder,
    /// ブックマーク。Box Web から普通に作れて一覧に並ぶ（#1858）。
    WebLink,
}

impl BoxItemKind {
    /// 一覧の項目が持つ 2 つの材料（`is_dir` と細分種別）から URL の経路を決める（#1873）。
    ///
    /// **ブックマークは `is_dir` に優先する。** Box の `web_link` はフォルダーを参照していても
    /// 項目そのものはフォルダーではなく、`/folder/{web_link の id}` は Box 内の 404 になる
    /// （参照先へ着くのは `/web_link/{id}` のほう）。
    ///
    /// `subkind` は列挙が運んでくる値で、Box 以外の FS と、種別を知り得ない経路
    /// （ツリーのノード＝常にフォルダー）では `None`。
    /// **Box 以外の細分種別は `is_dir` で決める。** Google のネイティブ形式（#1874）は
    /// Drive にしか無く、ここへ届く経路が無い——ただし `_ =>` で丸めずに名指しで倒すのは、
    /// 次に細分種別が増えたときコンパイラに「Box の URL 経路をどうするか」を問わせるため。
    pub fn from_item(is_dir: bool, subkind: Option<ItemSubkind>) -> Self {
        match subkind {
            Some(ItemSubkind::Bookmark) => Self::WebLink,
            Some(ItemSubkind::GoogleNative(_)) | None if is_dir => Self::Folder,
            Some(ItemSubkind::GoogleNative(_)) | None => Self::File,
        }
    }

    /// URL のリソース部（`/{segment}/{id}`）。
    fn segment(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Folder => "folder",
            Self::WebLink => "web_link",
        }
    }
}

/// Box の項目 ID からブラウザーで開ける URL を作る。Box の Web URL は種別ごとに経路が
/// 分かれており、**取り違えると Box 内の 404 ページになる**。ルートフォルダーの ID は `0`。
///
/// `web_link`（ブックマーク）の `/web_link/{id}` は Box 側が**参照先へリダイレクトする**
/// （実測 2026-08-26・#1859: `app.box.com/web_link/48284096920` →
/// `app.box.com/folder/394572347602`）。ブックマークを開くとリンク先へ着く、という
/// `.url` と同じ意味になるので、参照先 URL を API から引き直す必要は無い。
pub fn box_web_url(item_id: &str, kind: BoxItemKind) -> String {
    let id = if item_id.is_empty() { "0" } else { item_id };
    // ルートは種別に依らずフォルダー（ファイル `0` もブックマーク `0` も存在しない）。
    let kind = if id == "0" { BoxItemKind::Folder } else { kind };
    format!("https://app.box.com/{}/{}", kind.segment(), id)
}

/// WebDAV の接続情報とサーバー上の絶対パスから、ブラウザー／デスクトップ Office へ渡せる
/// HTTP(S) URL を作る（#870 のパスコピー / #1030 の外部オープン共通）。
///
/// - スキーム: `secure` なら `https`、でなければ `http`（`davs://` / `webdav://` は
///   ブラウザーが解釈できない NextFiler 内部の呼び名）。
/// - ポート: 既定（443 / 80）のときは省く。
/// - ユーザー名: `https://user@host/` はブラウザー側で警告・除去の対象になるため付けない
///   （資格情報は Office / ブラウザーが改めて尋ねる）。
/// - パス: 呼び出し側が渡すのは**デコード済み**のサーバーパスなので、セグメントごとに
///   パーセントエンコードし直す（空白を含む名前がそのままだと URL として壊れる）。
///
/// 生成されるのは項目そのものを指す**直リンク**で、拡張子で終わるため
/// [`office_uri::office_open_uri`](crate::domain::office_uri::office_open_uri) の直リンク判定を
/// そのまま満たす（個人用 OneDrive の `d.docs.live.net` と同じ形）。
pub fn webdav_web_url(host: &str, port: u16, path: &str, secure: bool) -> String {
    let scheme = if secure { "https" } else { "http" };
    let default_port = if secure { 443 } else { 80 };
    let authority = if port == default_port {
        host.to_string()
    } else {
        format!("{}:{}", host, port)
    };
    format!("{}://{}{}", scheme, authority, encode_url_path(path))
}

/// URL のパスをセグメント単位でパーセントエンコードする（区切りの `/` は保つ）。
///
/// 先頭の空セグメント（絶対パスの `/`）は空のまま保ち、`/foo/bar` を維持する。
pub fn encode_url_path(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            if seg.is_empty() {
                String::new()
            } else {
                urlencoding::encode(seg).into_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_drive_uses_open_id_for_items() {
        assert_eq!(
            google_drive_web_url("1AbC_xyz"),
            "https://drive.google.com/open?id=1AbC_xyz"
        );
    }

    // マイドライブは ID を持たないため固定 URL へ落とす（`open?id=root` は開けない）。
    #[test]
    fn google_drive_root_falls_back_to_my_drive() {
        for id in ["root", ""] {
            assert_eq!(
                google_drive_web_url(id),
                "https://drive.google.com/drive/my-drive"
            );
        }
    }

    // Box は種別ごとに URL 経路が違う。取り違えると Box 内の 404 ページになる
    // （実測 2026-08-26・#1859: web_link の id を `/file/` に載せると
    // 「お探しのページが見つかりません。」）。
    #[test]
    fn box_distinguishes_all_three_kinds() {
        assert_eq!(
            box_web_url("123456", BoxItemKind::File),
            "https://app.box.com/file/123456"
        );
        assert_eq!(
            box_web_url("123456", BoxItemKind::Folder),
            "https://app.box.com/folder/123456"
        );
        assert_eq!(
            box_web_url("123456", BoxItemKind::WebLink),
            "https://app.box.com/web_link/123456"
        );
    }

    // ルート ID `0` はファイル扱いで来てもフォルダー URL にする（ファイル `0` も
    // ブックマーク `0` も存在しない）。
    #[test]
    fn box_root_is_always_a_folder() {
        for id in ["0", ""] {
            for kind in [BoxItemKind::File, BoxItemKind::WebLink] {
                assert_eq!(box_web_url(id, kind), "https://app.box.com/folder/0");
            }
        }
    }

    // 一覧が運んでくる 2 つの材料から経路を決める（#1873）。`subkind` が無いときだけ
    // `is_dir` の 2 値で決まる。
    #[test]
    fn box_kind_from_item_maps_both_materials() {
        assert_eq!(BoxItemKind::from_item(true, None), BoxItemKind::Folder);
        assert_eq!(BoxItemKind::from_item(false, None), BoxItemKind::File);
        assert_eq!(
            BoxItemKind::from_item(false, Some(ItemSubkind::Bookmark)),
            BoxItemKind::WebLink
        );
    }

    // **ブックマークは `is_dir` に優先する。** 参照先がフォルダーでも項目自身はフォルダーでは
    // なく、`/folder/{web_link の id}` は Box 内の 404（参照先へ着くのは `/web_link/{id}`）。
    // `is_dir` を先に見る実装だと、この 1 本だけが落ちる。
    #[test]
    fn box_bookmark_wins_over_is_dir() {
        assert_eq!(
            BoxItemKind::from_item(true, Some(ItemSubkind::Bookmark)),
            BoxItemKind::WebLink
        );
        assert_eq!(
            box_web_url(
                "48284096920",
                BoxItemKind::from_item(true, Some(ItemSubkind::Bookmark))
            ),
            "https://app.box.com/web_link/48284096920"
        );
    }

    // `davs://` / `webdav://` は NextFiler 内部の呼び名なので、外へ出す URL は素の http(s)。
    #[test]
    fn webdav_maps_secure_flag_to_http_scheme() {
        assert_eq!(
            webdav_web_url("example.com", 8443, "/dav/f.txt", true),
            "https://example.com:8443/dav/f.txt"
        );
        assert_eq!(
            webdav_web_url("example.com", 8080, "/dav/f.txt", false),
            "http://example.com:8080/dav/f.txt"
        );
    }

    // 既定ポートは省く（`https://host:443/…` は貼り付け先で不審に見えるだけで情報を足さない）。
    #[test]
    fn webdav_omits_default_ports() {
        assert_eq!(
            webdav_web_url("example.com", 443, "/dav/f.txt", true),
            "https://example.com/dav/f.txt"
        );
        assert_eq!(
            webdav_web_url("example.com", 80, "/dav/f.txt", false),
            "http://example.com/dav/f.txt"
        );
        // 「既定」はスキームごとに違う。http の 443 / https の 80 は非既定なので省かない。
        assert_eq!(
            webdav_web_url("example.com", 80, "/dav/f.txt", true),
            "https://example.com:80/dav/f.txt"
        );
        assert_eq!(
            webdav_web_url("example.com", 443, "/dav/f.txt", false),
            "http://example.com:443/dav/f.txt"
        );
    }

    // 渡ってくるサーバーパスはデコード済み。そのまま出すと URL として壊れる。
    #[test]
    fn webdav_re_encodes_path_segments() {
        assert_eq!(
            webdav_web_url("nas.local", 443, "/dav/my file & co.xlsx", true),
            "https://nas.local/dav/my%20file%20%26%20co.xlsx"
        );
        // 区切りの `/` は保つ（エンコードするとパスが 1 セグメントに潰れる）。
        assert_eq!(
            webdav_web_url("nas.local", 443, "/dav/докс/報告書.docx", true),
            "https://nas.local/dav/%D0%B4%D0%BE%D0%BA%D1%81/\
             %E5%A0%B1%E5%91%8A%E6%9B%B8.docx"
        );
        // ルート。
        assert_eq!(
            webdav_web_url("nas.local", 443, "/", true),
            "https://nas.local/"
        );
    }

    /// 合成した URL は Office URI（`ms-excel:ofe|u|…`）に包める**直リンク**でなければならない
    /// （#1030 の眼目）。Doc.aspx のようなビューアー URL は包めず、包むと Office が
    /// 「コマンドを認識できなかった」で失敗する。
    #[test]
    fn webdav_url_is_a_direct_link_office_accepts() {
        let url = webdav_web_url("nas.local", 8443, "/dav/Book 1.xlsx", true);
        assert_eq!(
            crate::domain::office_uri::office_open_uri("Book 1.xlsx", &url),
            Some(format!("ms-excel:ofe|u|{url}"))
        );
    }
}
