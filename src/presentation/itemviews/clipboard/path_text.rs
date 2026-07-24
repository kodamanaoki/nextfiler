//! 選択項目を「クリップボードへ載せるテキスト」へ変換する純粋ロジック（#863）。
//!
//! [`PathTextKind`] の 3 種（フルパス / 名前のみ / 親フォルダーのパス）ごとに、選択エントリ群を
//! CRLF 区切りの 1 本の文字列へまとめる。Win32 に一切依存しないため、全 FS バリアントを
//! ユニットテストで検証できる（実際のクリップボード投入は
//! [`set_clipboard_text`](super::set_clipboard_text)）。
//!
//! ## 文字列化の方針
//!
//! 「貼り付け先で実際に使えること」を最優先し、FS の種類ごとに表現を変える。
//!
//! | バリアント | 出力 | 主な貼り付け先 |
//! |---|---|---|
//! | ローカル / UNC | ネイティブ物理パス（`C:\dir\a.txt`） | Explorer・コマンドライン |
//! | アーカイブ | `archive:///C:/a.zip!/dir/f.txt` | NextFiler のアドレスバー |
//! | OneDrive / SharePoint / Dropbox | 保持している `https://…`（元々 webUrl） | ブラウザ・アドレスバー |
//! | Google Drive | `https://drive.google.com/open?id=…` | ブラウザ |
//! | Box | `https://app.box.com/{file,folder}/…` | ブラウザ |
//! | WebDAV | `https://host/path`（`davs://` を素の HTTP(S) URL へ） | ブラウザ |
//! | SFTP / FTP / FTPS | `sftp://user@host:22/path` 等のスキーム URL | NextFiler のアドレスバー |
//!
//! Google Drive と Box は ID から Web URL を**合成**するため、ブラウザでは開けるが NextFiler の
//! アドレスバーへは貼り戻せない（`https://drive.google.com/open?id=…` → `gdrive://` の復元には
//! API 往復が要る）。逆にアーカイブと SFTP/FTP はブラウザで開ける形式が存在しないため、
//! アドレスバーへ貼り戻せる正規表現を採る。OneDrive / SharePoint / Dropbox は
//! [`VirtualPath`] が保持している値がそもそも webUrl なので両立する。

use crate::domain::virtual_path::VirtualPath;

/// クリップボードへ載せるパステキストの種類（#863）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathTextKind {
    /// 項目自身のフルパス。
    Full,
    /// 項目の名前のみ（拡張子を含む）。
    Name,
    /// 項目が属するフォルダーのパス。
    Parent,
}

/// 1 選択エントリ。`path` は項目の位置、`name` は一覧に出ている**実名**、`is_dir` は
/// フォルダーか。
///
/// `name` をパスから導かないのは、Google Drive / Box のパス末尾が ID（表示名が空のことがある）
/// で、パス由来だと `0B1x…` のような ID が名前として出てしまうため。`is_dir` は Box の Web URL が
/// ファイルとフォルダーで別形式（`/file/{id}` と `/folder/{id}`）なことにだけ効く。
pub struct SelectedEntry {
    pub path: VirtualPath,
    pub name: String,
    pub is_dir: bool,
}

/// 選択エントリ群をクリップボード用の 1 本のテキストにする。
///
/// 区切りは **CRLF**（Windows のテキスト貼り付け先に合わせる）、引用符は付けず、末尾改行も
/// 付けない。[`PathTextKind::Parent`] は順序を保ったまま重複を除く（同一フォルダー内の複数選択で
/// 同じパスが並ぶのを避ける。`search://` の結果のように複数フォルダーへまたがる選択では
/// 複数行になる）。親を持たない項目（ルート）は行を作らない。
///
/// 生成できる行が 1 つも無いときは `None`（呼び出し側はクリップボードを触らない）。
pub fn build_text(entries: &[SelectedEntry], kind: PathTextKind) -> Option<String> {
    let mut lines: Vec<String> = Vec::with_capacity(entries.len());
    for entry in entries {
        match kind {
            PathTextKind::Full => lines.push(path_text(&entry.path, entry.is_dir)),
            PathTextKind::Name => lines.push(entry.name.clone()),
            PathTextKind::Parent => {
                if let Some(parent) = entry.path.parent() {
                    // 親は必ずフォルダー。
                    let text = path_text(&parent, true);
                    if !lines.contains(&text) {
                        lines.push(text);
                    }
                }
            }
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some(lines.join("\r\n"))
}

/// 1 つの [`VirtualPath`] を貼り付け用の文字列にする。`is_dir` はフォルダーか（Box のみ使用）。
///
/// 方針はモジュール冒頭の表を参照。
pub fn path_text(vpath: &VirtualPath, is_dir: bool) -> String {
    match vpath {
        // ローカル / UNC はネイティブ物理パス。Explorer やコマンドラインへそのまま貼れる形が
        // 圧倒的に多い用途なので、`file:///C:/…` にはしない。疑似ルート（`pinned://` 等）は
        // `to_string_lossy` がそのまま生の文字列を返す。
        VirtualPath::Physical(p) => p.to_string_lossy().to_string(),
        // アーカイブ内はネイティブ表記（`C:\a.zip\f.txt`）にすると存在しないパスになるため、
        // アドレスバーへ貼り戻せる正規 URL を使う。
        VirtualPath::Archive { .. } => vpath.to_canonical_url(),
        // これらは VirtualPath が保持している値がそもそも webUrl。ブラウザでもアドレスバーでも
        // そのまま通る。
        VirtualPath::OneDrive { url }
        | VirtualPath::SharePoint { url }
        | VirtualPath::Dropbox { url } => url.clone(),
        VirtualPath::GoogleDrive { segments } => google_drive_web_url(segments),
        VirtualPath::Box { segments } => box_web_url(segments, is_dir),
        // WebDAV は中身が素の HTTP(S) なので、ブラウザで開ける URL へ戻す。
        VirtualPath::WebDav {
            host,
            port,
            path,
            secure,
            ..
        } => webdav_web_url(host, *port, path, *secure),
        // SFTP / FTP / FTPS はブラウザで開ける形式が無い。人間可読でアドレスバーへ貼り戻せる
        // スキーム URL をそのまま使う。検索ロケーション（`search://`）も同様。
        _ => vpath.address_bar_path(),
    }
}

/// Google Drive の項目 ID からブラウザで開ける URL を作る。
///
/// `open?id=` はファイル・フォルダーのどちらでも Google 側が適切なビューへ振り分けるため、
/// 種別を知らなくてよい。ルート（`root`）だけは ID を持たないマイドライブなので固定 URL。
fn google_drive_web_url(segments: &[(String, String)]) -> String {
    match segments.last() {
        Some((id, _)) if id != "root" => {
            format!("https://drive.google.com/open?id={}", id)
        }
        _ => "https://drive.google.com/drive/my-drive".to_string(),
    }
}

/// Box の項目 ID からブラウザで開ける URL を作る。Box の Web URL はファイルとフォルダーで
/// 経路が異なるため `is_dir` で分岐する。ルートフォルダーの ID は `0`。
fn box_web_url(segments: &[(String, String)], is_dir: bool) -> String {
    let id = segments
        .last()
        .map(|(id, _)| id.as_str())
        .unwrap_or("0")
        .to_string();
    if is_dir || id == "0" {
        format!("https://app.box.com/folder/{}", id)
    } else {
        format!("https://app.box.com/file/{}", id)
    }
}

/// WebDAV の接続情報をブラウザで開ける HTTP(S) URL にする。
///
/// - スキーム: `secure` なら `https`、でなければ `http`（`davs://` / `webdav://` は
///   ブラウザが解釈できない NextFiler 内部の呼び名）。
/// - ポート: 既定（443 / 80）のときは省く。
/// - ユーザー名: `https://user@host/` はブラウザ側で警告・除去の対象になるため付けない。
fn webdav_web_url(host: &str, port: u16, path: &str, secure: bool) -> String {
    let scheme = if secure { "https" } else { "http" };
    let default_port = if secure { 443 } else { 80 };
    let authority = if port == default_port {
        host.to_string()
    } else {
        format!("{}:{}", host, port)
    };
    format!("{}://{}{}", scheme, authority, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(path: &str, name: &str, is_dir: bool) -> SelectedEntry {
        SelectedEntry {
            path: VirtualPath::from_string(path),
            name: name.to_string(),
            is_dir,
        }
    }

    fn local(path: &str, name: &str) -> SelectedEntry {
        entry(path, name, false)
    }

    #[test]
    fn local_paths_stay_native() {
        // Explorer / コマンドラインへ貼る用途が主なので `file://` 化しない。
        assert_eq!(
            path_text(
                &VirtualPath::Physical(PathBuf::from("C:\\dir\\a.txt")),
                false
            ),
            "C:\\dir\\a.txt"
        );
        // UNC も物理表記のまま。
        assert_eq!(
            path_text(
                &VirtualPath::Physical(PathBuf::from("\\\\srv\\share\\f.txt")),
                false
            ),
            "\\\\srv\\share\\f.txt"
        );
        // ドライブルートは末尾の `\` を保つ（address_bar_path と違い加工しない）。
        assert_eq!(
            path_text(&VirtualPath::Physical(PathBuf::from("C:\\")), true),
            "C:\\"
        );
    }

    #[test]
    fn archive_uses_canonical_url() {
        // `C:\a.zip\dir\f.txt` は実在しないパスになるため、アドレスバーへ貼り戻せる URL を出す。
        let vp = VirtualPath::from_string("archive:///C:/a.zip!/dir/f.txt");
        assert!(matches!(vp, VirtualPath::Archive { .. }), "前提: {:?}", vp);
        assert_eq!(path_text(&vp, false), "archive:///C:/a.zip!/dir/f.txt");
    }

    #[test]
    fn google_drive_becomes_browser_url() {
        // 末尾セグメントの ID から `open?id=` を作る。ファイル / フォルダーの区別は要らない。
        let vp = VirtualPath::GoogleDrive {
            segments: vec![
                ("root".into(), "Google Drive".into()),
                ("0B1x".into(), "Docs".into()),
                ("0B2y".into(), "memo.txt".into()),
            ],
        };
        assert_eq!(
            path_text(&vp, false),
            "https://drive.google.com/open?id=0B2y"
        );
        // ルートは ID を持たないのでマイドライブの固定 URL。
        let root = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        assert_eq!(
            path_text(&root, true),
            "https://drive.google.com/drive/my-drive"
        );
    }

    #[test]
    fn box_web_url_distinguishes_file_and_folder() {
        // Box の Web URL はファイルとフォルダーで経路が違うため is_dir で分ける。
        let vp = VirtualPath::Box {
            segments: vec![
                ("0".into(), "Box".into()),
                ("123".into(), "memo.txt".into()),
            ],
        };
        assert_eq!(path_text(&vp, false), "https://app.box.com/file/123");
        assert_eq!(path_text(&vp, true), "https://app.box.com/folder/123");
        // ルート（ID = 0）は is_dir に依らずフォルダー。
        let root = VirtualPath::Box {
            segments: vec![("0".into(), "Box".into())],
        };
        assert_eq!(path_text(&root, false), "https://app.box.com/folder/0");
    }

    #[test]
    fn graph_and_dropbox_pass_through_their_web_url() {
        // これらは VirtualPath が保持している値がそのまま webUrl。
        let od = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/u/Documents/r.xlsx".into(),
        };
        assert_eq!(
            path_text(&od, false),
            "https://contoso-my.sharepoint.com/personal/u/Documents/r.xlsx"
        );
        let db = VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home/work".into(),
        };
        assert_eq!(path_text(&db, true), "https://www.dropbox.com/home/work");
    }

    #[test]
    fn webdav_becomes_plain_http_url() {
        // `davs://` はブラウザが解釈できないので素の HTTPS へ。ユーザー名は落とす。
        let vp = VirtualPath::WebDav {
            host: "example.com".into(),
            port: 8443,
            user: "alice".into(),
            path: "/dav/f.txt".into(),
            secure: true,
        };
        assert_eq!(path_text(&vp, false), "https://example.com:8443/dav/f.txt");
        // 既定ポートは省く。
        let default_https = VirtualPath::WebDav {
            host: "example.com".into(),
            port: 443,
            user: "alice".into(),
            path: "/dav/f.txt".into(),
            secure: true,
        };
        assert_eq!(
            path_text(&default_https, false),
            "https://example.com/dav/f.txt"
        );
        // 平文は http。
        let plain = VirtualPath::WebDav {
            host: "example.com".into(),
            port: 80,
            user: String::new(),
            path: "/dav/f.txt".into(),
            secure: false,
        };
        assert_eq!(path_text(&plain, false), "http://example.com/dav/f.txt");
    }

    #[test]
    fn sftp_keeps_scheme_url() {
        // ブラウザで開ける形式が無いので、アドレスバーへ貼り戻せるスキーム URL のまま。
        let vp = VirtualPath::Sftp {
            host: "example.com".into(),
            port: 22,
            user: "alice".into(),
            path: "/srv/f.txt".into(),
        };
        assert_eq!(
            path_text(&vp, false),
            "sftp://alice@example.com:22/srv/f.txt"
        );
    }

    #[test]
    fn multiple_entries_join_with_crlf() {
        let entries = vec![
            local("C:\\dir\\a.txt", "a.txt"),
            local("C:\\dir\\b.txt", "b.txt"),
        ];
        assert_eq!(
            build_text(&entries, PathTextKind::Full).unwrap(),
            "C:\\dir\\a.txt\r\nC:\\dir\\b.txt"
        );
        assert_eq!(
            build_text(&entries, PathTextKind::Name).unwrap(),
            "a.txt\r\nb.txt"
        );
    }

    #[test]
    fn name_uses_real_name_not_path_tail() {
        // Google Drive のパス末尾は ID。一覧に出ている実名を使う。
        let entries = vec![SelectedEntry {
            path: VirtualPath::GoogleDrive {
                segments: vec![
                    ("root".into(), String::new()),
                    ("0B2y".into(), String::new()),
                ],
            },
            name: "memo.txt".into(),
            is_dir: false,
        }];
        assert_eq!(
            build_text(&entries, PathTextKind::Name).unwrap(),
            "memo.txt"
        );
    }

    #[test]
    fn parent_dedupes_preserving_order() {
        // 同一フォルダー内の複数選択は 1 行。複数フォルダーにまたがる選択（search:// の結果等）は
        // 出現順で複数行。
        let entries = vec![
            local("C:\\x\\a.txt", "a.txt"),
            local("C:\\y\\b.txt", "b.txt"),
            local("C:\\x\\c.txt", "c.txt"),
        ];
        assert_eq!(
            build_text(&entries, PathTextKind::Parent).unwrap(),
            "C:\\x\r\nC:\\y"
        );
    }

    #[test]
    fn parent_of_google_drive_item_is_parent_folder_url() {
        // 親は必ずフォルダーなので Box のような種別分岐の曖昧さが無い。
        let entries = vec![SelectedEntry {
            path: VirtualPath::GoogleDrive {
                segments: vec![
                    ("root".into(), "Google Drive".into()),
                    ("0B1x".into(), "Docs".into()),
                    ("0B2y".into(), "memo.txt".into()),
                ],
            },
            name: "memo.txt".into(),
            is_dir: false,
        }];
        assert_eq!(
            build_text(&entries, PathTextKind::Parent).unwrap(),
            "https://drive.google.com/open?id=0B1x"
        );
    }

    #[test]
    fn empty_selection_yields_none() {
        assert!(build_text(&[], PathTextKind::Full).is_none());
        assert!(build_text(&[], PathTextKind::Parent).is_none());
    }
}
