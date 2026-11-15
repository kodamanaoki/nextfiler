//! Converts items of cloud / remote file systems into Web URLs that can be handed to a browser or
//! an external app (#858 / #1030).
//!
//! The item paths of ID-based clouds (Google Drive / Box) are `gdrive://{id}` / `box://{id}`, and
//! WebDAV uses the internal representation "an absolute path on the server"; neither can be handed
//! to a browser as is. Because we want to keep the shape of the URL in the state where "only one
//! place per service knows it", it is put in domain as the common home for the path copy to the
//! clipboard (`path_text` in `presentation`, #863) and the external open at run time (each FS in
//! `infrastructure`, #858 / #1030). It deals only with pure functions that involve no API round
//! trip.
//!
//! **Whether the materials (arguments) can be gathered differs by route.** The run route can pay
//! one round trip, so it can ask the server for the kind before calling, but the path copy is
//! synchronous processing on the UI thread and cannot hold a round trip (#1859). So **it is carried
//! along at enumeration time** — the [`subkind`](crate::domain::file_system::ItemSubkind) of
//! `FileItem` holds the kinds that spill out of the two values of `FileType`, and
//! [`BoxItemKind::from_item`] maps it to the URL route (#1873). The functions placed here are
//! made so that **they can be called with the same precision from any route**, and have no entry
//! that rounds by `is_dir` alone.

use super::file_system::ItemSubkind;

/// Builds a URL that opens in a browser from the item ID of Google Drive.
///
/// For `open?id=`, Google dispatches to the appropriate view for either a file or a folder, so the
/// kind need not be known. For the root (`root`) and an unknown ID it is a fixed URL, because My
/// Drive has no ID.
pub fn google_drive_web_url(file_id: &str) -> String {
    if file_id.is_empty() || file_id == "root" {
        "https://drive.google.com/drive/my-drive".to_string()
    } else {
        format!("https://drive.google.com/open?id={}", file_id)
    }
}

/// The kind of item that decides the URL route of Box Web (#1859).
///
/// **`is_dir: bool` is not enough.** The Box listing also contains `web_link` (bookmarks), and
/// [`BoxEntry::to_file_item`](crate::infrastructure::box_filesystem::models::BoxEntry::to_file_item)
/// passes everything other than a folder as `File`, so if it were received as two values a bookmark
/// would turn into `/file/{id}`. It is received as three values so that **the caller must answer the
/// kind** (the same policy as `ItemKind::delete_query`, avoiding the shape where a wildcard answers
/// a default when a family is added). The mapping from the materials the caller holds (`is_dir` and
/// [`ItemSubkind`]) has [`from_item`](Self::from_item) as its only place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BoxItemKind {
    File,
    Folder,
    /// A bookmark. It can be created normally from Box Web and appears in the listing (#1858).
    WebLink,
}

impl BoxItemKind {
    /// Decides the URL route from the two materials a listed item holds (`is_dir` and the
    /// subdivided kind) (#1873).
    ///
    /// **A bookmark takes precedence over `is_dir`.** Even if a Box `web_link` references a folder,
    /// the item itself is not a folder, and `/folder/{the id of the web_link}` is a 404 inside Box
    /// (it is `/web_link/{id}` that reaches the referent).
    ///
    /// `subkind` is a value that enumeration carries, and is `None` for FSes other than Box and for
    /// routes that cannot know the kind (a tree node = always a folder).
    /// **Subdivided kinds other than Box are decided by `is_dir`.** Google's native formats (#1874)
    /// exist only in Drive and there is no route by which they reach here — but they are named and
    /// dispatched rather than rounded with `_ =>` so that, the next time a subdivided kind is added,
    /// the compiler asks "what should the Box URL route be".
    pub fn from_item(is_dir: bool, subkind: Option<ItemSubkind>) -> Self {
        match subkind {
            Some(ItemSubkind::Bookmark) => Self::WebLink,
            Some(ItemSubkind::GoogleNative(_) | ItemSubkind::GoogleApp(_)) | None if is_dir => {
                Self::Folder
            }
            Some(ItemSubkind::GoogleNative(_) | ItemSubkind::GoogleApp(_)) | None => Self::File,
        }
    }

    /// The resource part of the URL (`/{segment}/{id}`).
    fn segment(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Folder => "folder",
            Self::WebLink => "web_link",
        }
    }
}

/// Builds a URL that opens in a browser from the item ID of Box. Box's Web URL has a different
/// route per kind, and **mixing them up gives a 404 page inside Box**. The ID of the root folder is
/// `0`.
///
/// For `/web_link/{id}` of a `web_link` (bookmark), Box **redirects to the referent** (measured
/// 2026-08-26, #1859: `app.box.com/web_link/48284096920` → `app.box.com/folder/394572347602`).
/// Opening a bookmark lands at the link target, which is the same meaning as a `.url`, so there is
/// no need to look up the referent URL again from the API.
pub fn box_web_url(item_id: &str, kind: BoxItemKind) -> String {
    let id = if item_id.is_empty() { "0" } else { item_id };
    // The root is a folder regardless of the kind (neither a file `0` nor a bookmark `0` exists).
    let kind = if id == "0" { BoxItemKind::Folder } else { kind };
    format!("https://app.box.com/{}/{}", kind.segment(), id)
}

/// Builds an HTTP(S) URL that can be handed to a browser / desktop Office, from the WebDAV
/// connection information and the absolute path on the server (common to the path copy of #870 and
/// the external open of #1030).
///
/// - Scheme: `https` if `secure`, otherwise `http` (`davs://` / `webdav://` are NextFiler-internal
///   names that a browser cannot interpret).
/// - Port: omitted when it is the default (443 / 80).
/// - User name: `https://user@host/` is subject to a warning or stripping on the browser side, so
///   it is not attached (Office / the browser asks for the credentials again).
/// - Path: what the caller passes is the **decoded** server path, so it is percent-encoded again
///   per segment (a name that contains whitespace would break as a URL if left as is).
///
/// What is produced is a **direct link** pointing at the item itself, and because it ends with an
/// extension it satisfies the direct-link check of
/// [`office_uri::office_open_uri`](crate::domain::office_uri::office_open_uri) as is (the same
/// shape as `d.docs.live.net` of personal OneDrive).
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

/// Percent-encodes the path of a URL per segment (the separator `/` is kept).
///
/// The leading empty segment (the `/` of an absolute path) is kept empty, which preserves
/// `/foo/bar`.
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

    // My Drive has no ID, so it falls to a fixed URL (`open?id=root` cannot be opened).
    #[test]
    fn google_drive_root_falls_back_to_my_drive() {
        for id in ["root", ""] {
            assert_eq!(
                google_drive_web_url(id),
                "https://drive.google.com/drive/my-drive"
            );
        }
    }

    // Box has a different URL route per kind. Mixing them up gives a 404 page inside Box
    // (measured 2026-08-26, #1859: putting the id of a web_link on `/file/` gives
    // `お探しのページが見つかりません。`).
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

    // The root ID `0` becomes a folder URL even when it arrives treated as a file (neither a file
    // `0` nor a bookmark `0` exists).
    #[test]
    fn box_root_is_always_a_folder() {
        for id in ["0", ""] {
            for kind in [BoxItemKind::File, BoxItemKind::WebLink] {
                assert_eq!(box_web_url(id, kind), "https://app.box.com/folder/0");
            }
        }
    }

    // The route is decided from the two materials the listing carries (#1873). Only when there is no
    // `subkind` is it decided by the two values of `is_dir`.
    #[test]
    fn box_kind_from_item_maps_both_materials() {
        assert_eq!(BoxItemKind::from_item(true, None), BoxItemKind::Folder);
        assert_eq!(BoxItemKind::from_item(false, None), BoxItemKind::File);
        assert_eq!(
            BoxItemKind::from_item(false, Some(ItemSubkind::Bookmark)),
            BoxItemKind::WebLink
        );
    }

    // A Google app kind that cannot be exported (#3066) routes like an ordinary item.
    #[test]
    fn box_kind_google_app_follows_is_dir() {
        use crate::domain::google_export::GoogleAppKind;
        let form = Some(ItemSubkind::GoogleApp(GoogleAppKind::Form));
        assert_eq!(BoxItemKind::from_item(false, form), BoxItemKind::File);
        assert_eq!(BoxItemKind::from_item(true, form), BoxItemKind::Folder);
    }

    // **A bookmark takes precedence over `is_dir`.** Even if the referent is a folder, the item
    // itself is not a folder, and `/folder/{the id of the web_link}` is a 404 inside Box (it is
    // `/web_link/{id}` that reaches the referent). An implementation that looks at `is_dir` first
    // fails only this one test.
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

    // `davs://` / `webdav://` are NextFiler-internal names, so the URL that goes outside is plain
    // http(s).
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

    // The default port is omitted (`https://host:443/…` only looks suspicious where it is pasted
    // and adds no information).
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
        // The "default" differs per scheme. 443 for http and 80 for https are non-default, so they
        // are not omitted.
        assert_eq!(
            webdav_web_url("example.com", 80, "/dav/f.txt", true),
            "https://example.com:80/dav/f.txt"
        );
        assert_eq!(
            webdav_web_url("example.com", 443, "/dav/f.txt", false),
            "http://example.com:443/dav/f.txt"
        );
    }

    // The server path that arrives is already decoded. Emitting it as is would break as a URL.
    #[test]
    fn webdav_re_encodes_path_segments() {
        assert_eq!(
            webdav_web_url("nas.local", 443, "/dav/my file & co.xlsx", true),
            "https://nas.local/dav/my%20file%20%26%20co.xlsx"
        );
        // The separator `/` is kept (encoding it would collapse the path into one segment).
        assert_eq!(
            webdav_web_url("nas.local", 443, "/dav/докс/報告書.docx", true),
            "https://nas.local/dav/%D0%B4%D0%BE%D0%BA%D1%81/\
             %E5%A0%B1%E5%91%8A%E6%9B%B8.docx"
        );
        // The root.
        assert_eq!(
            webdav_web_url("nas.local", 443, "/", true),
            "https://nas.local/"
        );
    }

    /// The synthesized URL must be a **direct link** that can be wrapped in an Office URI
    /// (`ms-excel:ofe|u|…`) (the point of #1030). A viewer URL such as Doc.aspx cannot be wrapped,
    /// and if wrapped, Office fails with an error saying it could not recognize the command
    /// (`コマンドを認識できなかった`).
    #[test]
    fn webdav_url_is_a_direct_link_office_accepts() {
        let url = webdav_web_url("nas.local", 8443, "/dav/Book 1.xlsx", true);
        assert_eq!(
            crate::domain::office_uri::office_open_uri("Book 1.xlsx", &url),
            Some(format!("ms-excel:ofe|u|{url}"))
        );
    }
}
