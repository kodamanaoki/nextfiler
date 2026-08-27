//! インターネットショートカット（`.url`）の解釈（#1055）。
//!
//! `.url` は INI 形式のテキストで、`[InternetShortcut]` セクションの `URL=` 行にリンク先が
//! 入る。ここに置くのは **純粋な解釈だけ**（ファイル読み取りは infrastructure 側）:
//!
//! 1. [`parse_internet_shortcut`] — INI テキストから `URL=` の値を取り出す。
//! 2. [`cloud_location_for_url`] — その URL が NextFiler でブラウズできるクラウドの
//!    **フォルダー**を指すなら [`VirtualPath`] を返す。
//!
//! Google Drive / Box は対象外。両者はフラット ID 方式で、https URL から内部 ID を引くには
//! API 往復が要る（そもそも `VirtualPath::from_string` は https URL をこの 2 つへは解釈しない）。

use super::virtual_path::VirtualPath;

/// `.url`（INI 形式）から `[InternetShortcut]` セクションの `URL=` の値を取り出す。
///
/// 取り出せない（セクションが無い／`URL=` が無い／値が空）場合は `None`。呼び出し側は
/// 従来どおりシェルへ委譲する。
///
/// 実ファイルの揺れを許容する:
///
/// - 先頭の BOM（U+FEFF）
/// - セクション名・キー名の大小混在（`[INTERNETSHORTCUT]` / `Url=`）
/// - 他キーの混在（`IconFile` / `IconIndex` / `HotKey` / `Modified`）
/// - 他セクションの混在（`[{000214A0-0000-0000-C000-000000000046}]` 等）。**そちらの `URL=`
///   は拾わない**（別セクションのキーを取り違えると無関係な場所へ飛ぶ）
///
/// 値に含まれる `=` は分割しない（`https://…?a=1` を壊さないため最初の `=` だけで切る）。
pub fn parse_internet_shortcut(content: &str) -> Option<String> {
    let mut in_section = false;
    for line in content.trim_start_matches('\u{FEFF}').lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_section = name.trim().eq_ignore_ascii_case("InternetShortcut");
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("URL") {
            continue;
        }
        let value = value.trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// `.url` のリンク先 URL が、NextFiler でブラウズできるクラウドの**フォルダー**を指すなら
/// その [`VirtualPath`] を返す。
///
/// 対象は SharePoint / OneDrive / Dropbox の 3 つ（Google Drive / Box は本モジュール冒頭の
/// とおり対象外）。一般 Web URL は `None` になり、呼び出し側はブラウザーへ落とす。
///
/// **`from_string` に渡す前に URL の実ホストを照合する**（[`is_cloud_host`]）。`from_string` の
/// クラウド判定は URL 全体への `contains()` なので、
/// `https://example.com/r?to=https://onedrive.live.com/Docs` のようなリダイレクト URL まで
/// OneDrive と解釈してしまう。`.url` の中身は他人が作ったファイルから来るため、ここで
/// ホストを固めておかないと一般 Web URL がペイン遷移（→ 列挙エラー）へ流れる。
///
/// 共有リンク（`/:f:/s/…` / `1drv.ms/f/…` / Dropbox の `…/scl/fo/…`）は**そのまま**返す。
/// 正規 URL への解決はナビゲーション側（`list_sharing_url` / `resolve_sharing_url` →
/// `SharingUrlResolver`）が担うので、ここで先回りして解決する必要はない（アドレスバーに
/// 共有リンクを貼ったときと同じ経路に乗る）。
///
/// **戻り値は「候補」で、フォルダーだと確定したわけではない。** 構文でファイルと判る共有
/// リンク（`/:x:/` 等）だけはここで落とすが、正規 URL がフォルダーかファイルかは URL からは
/// 決められない（[`is_definitely_file`] のコメント参照）。実体の確認は
/// [`ShortcutResolveJob`](crate::application::job_manager::ShortcutResolveJob) が
/// リンク先の FS へ `get_item()` を投げて行う。
pub fn cloud_location_for_url(url: &str) -> Option<VirtualPath> {
    if !is_cloud_host(url) {
        return None;
    }
    let vpath = VirtualPath::from_string(url);
    let target_url = match &vpath {
        VirtualPath::SharePoint { url }
        | VirtualPath::OneDrive { url }
        | VirtualPath::Dropbox { url } => url,
        _ => return None,
    };
    (!is_definitely_file(target_url)).then_some(vpath)
}

/// 解析した URL を**そのままブラウザーへ渡してよい**か（#1062）。
///
/// ローカルの `.url` はシェルに丸投げするのでスキームの選別も OS 任せでよいが、リモート上の
/// `.url` は `.url` 自体をシェルへ渡せず、こちらが解析した URL を直接 `ShellExecuteW` に
/// 渡すことになる。`.url` の中身は他人が作ったファイルから来るため、通常の Web リンク
/// （`http` / `https`）に限る。それ以外は呼び出し側が `Unresolved`（＝従来経路）へ落とす。
pub fn is_browser_openable_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|parsed| matches!(parsed.scheme(), "http" | "https"))
}

/// URL の**実ホスト**が対応クラウドのものか（`contains()` ではなく `Url::host_str()` で照合）。
///
/// `https` 以外は無条件に対象外。3 サービスとも https のみを扱い、`VirtualPath` 側の判定も
/// `https://` 始まりを要求している。
fn is_cloud_host(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    // SharePoint / OneDrive for Business はテナント固有のサブドメイン。末尾一致で見る
    // （`.` を含めないと `evilsharepoint.com` を通してしまう）。
    host == "www.dropbox.com"
        || host == "onedrive.live.com"
        || host == "1drv.ms"
        || host.ends_with(".sharepoint.com")
}

/// クラウド URL が**ファイルだと構文から確定できる**か。
///
/// 確定できるのは共有リンクだけ。SharePoint / OneDrive の共有リンクは `/:f:/` `/:x:/` `/:w:/`
/// のようにパス先頭で対象種別を明示しており、`f` がフォルダー、それ以外はドキュメント。
/// 1drv.ms 短縮リンクもホスト直下の 1 文字セグメントが同じ役割を持ち、Dropbox は
/// `scl/fo` `sh` がフォルダー・`scl/fi` `s` がファイル（#1806）。共有リンクは `get_item()` で
/// 実体を引けない（共有リンクの API は別経路）ので、**この構文が唯一の手掛かり**。
///
/// 正規 URL については何も判定しない（`false` を返す）。末尾セグメントの拡張子で推測する手も
/// あるが、`README` のような拡張子なしファイルをフォルダーと誤判定し、遷移して列挙エラーに
/// なる。逆に拡張子なしをファイル扱いにすると**拡張子を持たない通常のフォルダー**が軒並み
/// ブラウザー行きになり本機能が成立しない。構文では決着しないため、正規 URL は
/// [`ShortcutResolveJob`](crate::application::job_manager::ShortcutResolveJob) が
/// リンク先の FS へ `get_item()` を投げて実体で確定させる。
fn is_definitely_file(url: &str) -> bool {
    let path = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    // クエリ（`?e=xxxx`）とフラグメントを落としてからセグメントへ割る。
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap_or(path)
        .trim_end_matches('/');
    let mut segments = path.split('/').filter(|s| !s.is_empty());
    // 先頭はホスト。以降がパスセグメント。
    let host = segments.next().unwrap_or("");
    let segments: Vec<&str> = segments.collect();

    sharing_kind_marker(host, &segments).is_some_and(|kind| kind != "f")
}

/// 共有リンクの対象種別マーカー（`f` = フォルダー、`x`/`w`/`b` 等 = ファイル）を返す。
/// 共有リンクでなければ `None`。
///
/// - SharePoint / OneDrive for Business: `https://{host}/:f:/s/{site}/{id}`
///   → 先頭セグメントが `:f:` 形式
/// - 個人用 OneDrive 短縮リンク: `https://1drv.ms/f/c/{cid}/{id}`
///   → 先頭セグメントが 1 文字
/// - Dropbox（#1806）: `…/scl/fo/{id}/…`（フォルダー）/ `…/scl/fi/{id}/…`（ファイル）と、
///   旧形式の `…/sh/{key}/…`（フォルダー）/ `…/s/{key}/{名前}`（ファイル）
///
/// **綴りが共有リンクかどうかの判定は [`VirtualPath::is_dropbox_sharing_url`] が唯一のソース**
/// で、ここが決めるのは「その共有リンクがファイルかフォルダーか」だけ。
fn sharing_kind_marker<'a>(host: &str, segments: &[&'a str]) -> Option<&'a str> {
    let first = segments.first()?;
    if host.eq_ignore_ascii_case("1drv.ms") {
        return (first.len() == 1).then_some(*first);
    }
    if host.eq_ignore_ascii_case("www.dropbox.com") {
        // `&'static str` は `&'a str` として返せる（`'static: 'a`）。
        return match (*first, segments.get(1).copied()) {
            ("scl", Some("fo")) | ("sh", _) => Some("f"),
            ("scl", Some("fi")) | ("s", _) => Some("file"),
            // `/home/…` の通常 URL はここへ来ても共有リンクではない。
            _ => None,
        };
    }
    first
        .strip_prefix(':')
        .and_then(|s| s.strip_suffix(':'))
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows が書き出す素直な `.url`。
    #[test]
    fn parses_plain_internet_shortcut() {
        let content = "[InternetShortcut]\r\nURL=https://example.com/\r\n";
        assert_eq!(
            parse_internet_shortcut(content).as_deref(),
            Some("https://example.com/")
        );
    }

    /// BOM 付きで保存された `.url`。BOM を残すとセクション行が `\u{FEFF}[InternetShortcut]`
    /// になり、セクション判定が丸ごと外れる。
    #[test]
    fn parses_with_utf8_bom() {
        let content = "\u{FEFF}[InternetShortcut]\r\nURL=https://example.com/\r\n";
        assert_eq!(
            parse_internet_shortcut(content).as_deref(),
            Some("https://example.com/")
        );
    }

    /// セクション名・キー名の大小は問わない。
    #[test]
    fn parses_case_insensitive_section_and_key() {
        let content = "[INTERNETSHORTCUT]\nUrl=https://example.com/\n";
        assert_eq!(
            parse_internet_shortcut(content).as_deref(),
            Some("https://example.com/")
        );
    }

    /// アイコン等の他キーが混ざっていても `URL=` を拾う。
    #[test]
    fn parses_with_other_keys() {
        let content = "[InternetShortcut]\r\nIDList=\r\nIconFile=C:\\icons\\a.ico\r\nIconIndex=0\r\nURL=https://example.com/x\r\nHotKey=0\r\n";
        assert_eq!(
            parse_internet_shortcut(content).as_deref(),
            Some("https://example.com/x")
        );
    }

    /// `URL=` を欠く `.url` は `None`（呼び出し側は従来どおりシェルへ委譲する）。
    #[test]
    fn returns_none_without_url_key() {
        let content = "[InternetShortcut]\r\nIconIndex=0\r\n";
        assert_eq!(parse_internet_shortcut(content), None);
        // 値が空のものも「取り出せなかった」扱いにする。
        assert_eq!(
            parse_internet_shortcut("[InternetShortcut]\r\nURL=\r\n"),
            None
        );
        // そもそも INI でないファイル。
        assert_eq!(parse_internet_shortcut("not a shortcut at all"), None);
    }

    /// 他セクションの `URL=` は拾わない。取り違えると無関係な場所へ飛ぶ。
    #[test]
    fn ignores_url_in_other_sections() {
        let content = concat!(
            "[{000214A0-0000-0000-C000-000000000046}]\r\n",
            "Prop3=19,2\r\n",
            "URL=https://decoy.example.com/\r\n",
            "[InternetShortcut]\r\n",
            "URL=https://real.example.com/\r\n",
        );
        assert_eq!(
            parse_internet_shortcut(content).as_deref(),
            Some("https://real.example.com/")
        );
        // セクション見出しより前に置かれた `URL=` も拾わない。
        assert_eq!(
            parse_internet_shortcut("URL=https://decoy.example.com/\r\n[InternetShortcut]\r\n"),
            None
        );
    }

    /// 値に `=` を含む URL を切り詰めない。
    #[test]
    fn keeps_equals_sign_in_value() {
        let content = "[InternetShortcut]\r\nURL=https://example.com/a?b=1&c=2\r\n";
        assert_eq!(
            parse_internet_shortcut(content).as_deref(),
            Some("https://example.com/a?b=1&c=2")
        );
    }

    /// SharePoint / OneDrive Business / Dropbox のフォルダー URL は遷移対象。
    #[test]
    fn maps_cloud_folder_urls_to_virtual_path() {
        assert!(matches!(
            cloud_location_for_url(
                "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports"
            ),
            Some(VirtualPath::SharePoint { .. })
        ));
        assert!(matches!(
            cloud_location_for_url(
                "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Work"
            ),
            Some(VirtualPath::OneDrive { .. })
        ));
        assert!(matches!(
            cloud_location_for_url("https://www.dropbox.com/home/Projects"),
            Some(VirtualPath::Dropbox { .. })
        ));
    }

    /// **Dropbox の共有リンクはフォルダーだけが遷移対象**（#1806）。
    ///
    /// #1800 の時点では解決経路が無かったため 3 形すべてを `None`（＝ブラウザー委譲）にして
    /// いた。#1806 で `resolve_sharing_url` が付いたので、SharePoint / OneDrive の共有リンクと
    /// 同じ扱い——遷移対象として返し、正規 URL への解決はナビゲーション側が担う——へ揃える。
    ///
    /// **ファイルの共有リンク（`scl/fi` / 旧 `s`）は従来どおりブラウザーへ落とす。** 綴りだけで
    /// ファイルと確定できる（[`is_definitely_file`]）ので、`.url` をダブルクリックした利用者の
    /// 意図は「そのファイルを開く」であって「そのファイルが入っているフォルダーを開く」では
    /// ない。アドレスバーへ貼ったときに親フォルダーへ解決するのとは**入口が違うので答えも違う**。
    #[test]
    fn maps_dropbox_folder_sharing_links_but_not_file_ones() {
        for url in [
            "https://www.dropbox.com/scl/fo/def456/AAA?rlkey=k",
            // 旧形式のフォルダー共有リンク。
            "https://www.dropbox.com/sh/hij012/AAB?dl=0",
        ] {
            assert!(
                matches!(cloud_location_for_url(url), Some(VirtualPath::Dropbox { url: u }) if u == url),
                "フォルダーの共有リンクは遷移対象（綴りはそのまま）: {url}"
            );
        }
        for url in [
            "https://www.dropbox.com/scl/fi/abc123/report.xlsx?rlkey=k&dl=0",
            "https://www.dropbox.com/s/xyz789/notes.txt?dl=0",
        ] {
            assert_eq!(
                cloud_location_for_url(url),
                None,
                "ファイルの共有リンクはブラウザーへ落とすこと: {url}"
            );
        }
        // 共有リンクですらない dropbox.com のページは従来どおり対象外。
        assert_eq!(
            cloud_location_for_url("https://www.dropbox.com/login"),
            None
        );
    }

    /// 一般 Web URL は遷移対象にしない（従来どおりブラウザーで開く）。
    #[test]
    fn rejects_generic_web_urls() {
        assert_eq!(cloud_location_for_url("https://example.com"), None);
        assert_eq!(
            cloud_location_for_url("https://example.com/docs/index"),
            None
        );
        assert_eq!(cloud_location_for_url("http://intranet/share"), None);
        // Google Drive / Box の https URL は対象外（`from_string` もクラウドへは解釈しない）。
        assert_eq!(
            cloud_location_for_url("https://drive.google.com/drive/folders/abc123"),
            None
        );
        assert_eq!(
            cloud_location_for_url("https://app.box.com/folder/123"),
            None
        );
    }

    /// ホストが対応クラウドでない URL は、クラウド名を**含んでいても**対象にしない。
    ///
    /// `VirtualPath::from_string` のクラウド判定は URL 全体への `contains()` なので、
    /// リダイレクト URL のクエリに OneDrive の URL が入っているだけで OneDrive と解釈される。
    /// `.url` の中身は他人が作ったファイルから来るため、ここを通すと一般 Web URL が
    /// ペイン遷移（→ 列挙エラー）へ流れ、「一般 Web URL はブラウザー」の受け入れ条件が壊れる。
    #[test]
    fn rejects_urls_whose_host_is_not_cloud() {
        assert_eq!(
            cloud_location_for_url("https://example.com/r?to=https://onedrive.live.com/Documents"),
            None,
            "クエリに OneDrive URL を埋めたリダイレクトを OneDrive 扱いしてはいけない"
        );
        assert_eq!(
            cloud_location_for_url("https://example.com/1drv.ms/f/AbCdEf"),
            None,
            "パスに 1drv.ms を含むだけの URL を共有リンク扱いしてはいけない"
        );
        assert_eq!(
            cloud_location_for_url("https://example.com/x/-my.sharepoint.com/Documents"),
            None
        );
        // ドメイン末尾一致は `.` 込みで見る（`evilsharepoint.com` を通さない）。
        assert_eq!(
            cloud_location_for_url("https://evilsharepoint.com/sites/T/Docs/Reports"),
            None
        );
        // https 以外は対象外。
        assert_eq!(
            cloud_location_for_url("http://contoso.sharepoint.com/sites/T/Docs/Reports"),
            None
        );
        // URL として解釈できないものも落とす。
        assert_eq!(cloud_location_for_url("not a url at all"), None);
    }

    /// 正規 URL は**拡張子で種別を決めない**。フォルダーもファイルも等しく候補として返し、
    /// 確定は `ShortcutResolveJob` の `get_item()` に委ねる。
    ///
    /// 以前は末尾セグメントの拡張子で推測していたが、`README` のような拡張子なしファイルを
    /// フォルダーと誤判定して遷移し、列挙エラーになった。逆に拡張子なしをファイル扱いにすると
    /// 拡張子を持たない**通常のフォルダー**が軒並みブラウザー行きになり本機能が成立しない。
    /// 構文では決着しないので推測そのものをやめた。
    #[test]
    fn returns_canonical_urls_as_candidates_regardless_of_extension() {
        for url in [
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports",
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/README",
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Q1%20Report.xlsx",
            "https://www.dropbox.com/home/Projects/notes.txt",
            // ホストのみ（個人用 OneDrive のルート locator はこの形）も候補に残す。
            "https://onedrive.live.com/",
            "https://www.dropbox.com/",
        ] {
            assert!(
                cloud_location_for_url(url).is_some(),
                "正規 URL は候補として返し、種別の確定は FS へ委ねるべき: {url}"
            );
        }
    }

    /// 共有リンクは種別マーカーで判定する。`:f:` / `1drv.ms/f/` がフォルダー。
    #[test]
    fn detects_sharing_link_kind_by_marker() {
        assert!(matches!(
            cloud_location_for_url("https://contoso.sharepoint.com/:f:/s/Team/Ec_AbC123?e=xYz"),
            Some(VirtualPath::SharePoint { .. })
        ));
        assert!(matches!(
            cloud_location_for_url("https://contoso.sharepoint.com/:f:/g/personal/u/Ec_AbC123"),
            Some(VirtualPath::SharePoint { .. })
        ));
        assert!(matches!(
            cloud_location_for_url("https://1drv.ms/f/c/1a2b3c/AbCdEf"),
            Some(VirtualPath::OneDrive { .. })
        ));
        // ドキュメントの共有リンク（`:x:` = Excel、`:w:` = Word）はブラウザーへ。
        assert_eq!(
            cloud_location_for_url("https://contoso.sharepoint.com/:x:/s/Team/Ec_AbC123?e=xYz"),
            None
        );
        assert_eq!(
            cloud_location_for_url("https://1drv.ms/w/c/1a2b3c/AbCdEf"),
            None
        );
    }

    /// リモート `.url` から直接ブラウザーへ渡してよいのは通常の Web リンクだけ（#1062）。
    #[test]
    fn accepts_only_http_urls_for_direct_browser_open() {
        assert!(is_browser_openable_url("https://example.com/docs"));
        assert!(is_browser_openable_url("http://intranet/share"));
        // シェルを介さず ShellExecuteW へ渡すので、他スキームは通さない。
        assert!(!is_browser_openable_url("file:///C:/Windows/System32"));
        assert!(!is_browser_openable_url("javascript:alert(1)"));
        assert!(!is_browser_openable_url(
            "ms-excel:ofe|u|https://example.com/a.xlsx"
        ));
        assert!(!is_browser_openable_url("not a url at all"));
    }

    /// ブラウザーのアドレスバーから取った `?id=` 付きポータル URL は、正規のパスへ解決した
    /// 形で候補にする（`from_string` の `resolve_onedrive_id_query`）。生の `?id=` のまま
    /// 渡すと FS 側が項目を引けない。
    #[test]
    fn resolves_onedrive_portal_id_query() {
        match cloud_location_for_url("https://onedrive.live.com/?id=%2FDocuments%2FPhotos") {
            Some(VirtualPath::OneDrive { url }) => {
                assert!(
                    url.ends_with("/Documents/Photos"),
                    "`?id=` をパスへ解決するべき: {url}"
                );
            }
            other => panic!("OneDrive の候補になるべき: {other:?}"),
        }
    }
}
