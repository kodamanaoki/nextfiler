//! クラウド／リモート FS の項目を、ブラウザーや外部アプリへ渡せる Web URL に変換する
//! （#858 / #1030）。
//!
//! ID ベースのクラウド（Google Drive / Box）の項目パスは `gdrive://{id}` / `box://{id}`、
//! WebDAV は「サーバー上の絶対パス」という内部表現で、そのままではブラウザーに渡せない。
//! URL の形は「サービスごとに 1 か所だけが知っている」状態を保ちたいため、
//! クリップボードへのパスコピー（`presentation` の `path_text`、#863）と実行時の外部オープン
//! （`infrastructure` の各 FS、#858 / #1030）の共通の置き場として domain に置く。
//! API 往復を伴わない純関数のみを扱う。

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

/// Box の項目 ID からブラウザーで開ける URL を作る。Box の Web URL はファイルとフォルダーで
/// 経路が異なるため `is_dir` で分岐する。ルートフォルダーの ID は `0`。
pub fn box_web_url(item_id: &str, is_dir: bool) -> String {
    let id = if item_id.is_empty() { "0" } else { item_id };
    if is_dir || id == "0" {
        format!("https://app.box.com/folder/{}", id)
    } else {
        format!("https://app.box.com/file/{}", id)
    }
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

    // Box はファイルとフォルダーで URL 経路が違う。取り違えると 404 になる。
    #[test]
    fn box_distinguishes_file_and_folder() {
        assert_eq!(
            box_web_url("123456", false),
            "https://app.box.com/file/123456"
        );
        assert_eq!(
            box_web_url("123456", true),
            "https://app.box.com/folder/123456"
        );
    }

    // ルート ID `0` はファイル扱いで来てもフォルダー URL にする（ファイル `0` は存在しない）。
    #[test]
    fn box_root_is_always_a_folder() {
        for id in ["0", ""] {
            assert_eq!(box_web_url(id, false), "https://app.box.com/folder/0");
        }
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
