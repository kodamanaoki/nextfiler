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
/// とおり対象外）。一般 Web URL は `None` になり、呼び出し側はブラウザへ落とす。
///
/// **`from_string` に渡す前に URL の実ホストを照合する**（[`is_cloud_host`]）。`from_string` の
/// クラウド判定は URL 全体への `contains()` なので、
/// `https://example.com/r?to=https://onedrive.live.com/Docs` のようなリダイレクト URL まで
/// OneDrive と解釈してしまう。`.url` の中身は他人が作ったファイルから来るため、ここで
/// ホストを固めておかないと一般 Web URL がペイン遷移（→ 列挙エラー）へ流れる。
///
/// 共有リンク（`/:f:/s/…` / `1drv.ms/f/…`）は**そのまま**返す。正規 URL への解決は
/// ナビゲーション側（`list_sharing_url` → `SharingUrlResolver`）が担うので、ここで先回りして
/// 解決する必要はない（アドレスバーに共有リンクを貼ったときと同じ経路に乗る）。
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
    points_to_folder(target_url).then_some(vpath)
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

/// クラウド URL がフォルダーを指していそうか。判定は 2 段:
///
/// 1. 共有リンクの種別マーカー。SharePoint / OneDrive の共有リンクは `/:f:/` `/:x:/` `/:w:/`
///    のようにパス先頭で対象種別を明示しており、`f` がフォルダー。1drv.ms 短縮リンクも
///    ホスト直下の 1 文字セグメントが同じ役割を持つ。**構文だけで確実に判る唯一の手掛かり**。
/// 2. マーカーが無ければ末尾セグメントの拡張子で**推測**する。拡張子があればファイル、
///    無ければフォルダー（`Reports` はフォルダー、`Q1.xlsx` はファイル）。
///
/// 2 は当て推量で、**誤りは両方向に起きる**:
///
/// - `2026.Q1` のようなドット付きフォルダー名 → ファイルと誤判定してブラウザへ落ちる。
///   軽い劣化（リンク先はブラウザで見られる）。
/// - `README` のような拡張子なしファイル → フォルダーと誤判定して遷移し、列挙エラーの
///   トーストになる。ブラウザへは落ちない。
///
/// 拡張子なしをファイル側に倒せば後者は消えるが、**フォルダー名は拡張子を持たないのが普通**
/// なので本Issue（クラウドのフォルダーへ遷移する）の主目的がほぼ達成できなくなる。構文だけで
/// これ以上は詰められず、確実に分けるにはリンク先の FS へ問い合わせる（`get_item()` の
/// `is_dir()`）しかない。その配線は #1063 が入れるので、そこで本関数を「種別を返す」形へ
/// 差し替えて解消する。
fn points_to_folder(url: &str) -> bool {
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

    if let Some(kind) = sharing_kind_marker(host, &segments) {
        return kind == "f";
    }
    let Some(last) = segments.last() else {
        // ホストのみ（`https://www.dropbox.com/` / `https://onedrive.live.com/`）は
        // ブラウズできるフォルダーではない。各サービスのルートはパスを持つ
        // （Dropbox は `/home`、OneDrive は疑似 FS `onedrive-root://`）ので、ここへ来るのは
        // サービスのトップページや `?id=` を解決できなかった URL。遷移させると列挙エラーに
        // なるだけなので、ブラウザで開かせる。
        return false;
    };
    !has_file_extension(&decode_segment(last))
}

/// 共有リンクの対象種別マーカー（`f` = フォルダー、`x`/`w`/`b` 等 = ファイル）を返す。
/// 共有リンクでなければ `None`。
///
/// - SharePoint / OneDrive for Business: `https://{host}/:f:/s/{site}/{id}`
///   → 先頭セグメントが `:f:` 形式
/// - 個人用 OneDrive 短縮リンク: `https://1drv.ms/f/c/{cid}/{id}`
///   → 先頭セグメントが 1 文字
fn sharing_kind_marker<'a>(host: &str, segments: &[&'a str]) -> Option<&'a str> {
    let first = segments.first()?;
    if host.eq_ignore_ascii_case("1drv.ms") {
        return (first.len() == 1).then_some(*first);
    }
    first
        .strip_prefix(':')
        .and_then(|s| s.strip_suffix(':'))
        .filter(|s| !s.is_empty())
}

/// セグメントが拡張子つき（＝ファイルらしい）か。`.` の後ろが 1〜8 文字の英数字なら拡張子。
fn has_file_extension(segment: &str) -> bool {
    segment.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && (1..=8).contains(&ext.len())
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
    })
}

/// URL パスセグメントをパーセントデコードする（`Q1%20Report.xlsx` → `Q1 Report.xlsx`）。
fn decode_segment(segment: &str) -> String {
    urlencoding::decode(segment)
        .map(|s| s.into_owned())
        .unwrap_or_else(|_| segment.to_string())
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

    /// 一般 Web URL は遷移対象にしない（従来どおりブラウザで開く）。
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
    /// ペイン遷移（→ 列挙エラー）へ流れ、「一般 Web URL はブラウザ」の受け入れ条件が壊れる。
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

    /// 拡張子の無い末尾セグメントはフォルダーとみなす（**既知の限界**）。
    ///
    /// `README` のようなクラウド上の拡張子なしファイルを指す `.url` は、ここでフォルダーと
    /// 誤判定されて遷移し、列挙エラーのトーストになる（ブラウザへ落ちない）。逆に倒すと
    /// 拡張子を持たない**通常のフォルダー**が軒並みブラウザ行きになり本機能が成立しないため、
    /// 構文だけではここが限界。確実に分けるにはリンク先 FS への問い合わせが要り、#1063 の
    /// 配線で解消する。現状の挙動をここで固定しておく。
    #[test]
    fn treats_extensionless_segment_as_folder_known_limitation() {
        assert!(
            cloud_location_for_url(
                "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports"
            )
            .is_some(),
            "拡張子なし＝通常のフォルダーは遷移対象（本機能の主目的）"
        );
        assert!(
            cloud_location_for_url(
                "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/README"
            )
            .is_some(),
            "拡張子なしファイルも現状はフォルダー扱い（#1063 で解消予定の既知の限界）"
        );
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
        // ドキュメントの共有リンク（`:x:` = Excel、`:w:` = Word）はブラウザへ。
        assert_eq!(
            cloud_location_for_url("https://contoso.sharepoint.com/:x:/s/Team/Ec_AbC123?e=xYz"),
            None
        );
        assert_eq!(
            cloud_location_for_url("https://1drv.ms/w/c/1a2b3c/AbCdEf"),
            None
        );
    }

    /// 正規 URL は末尾セグメントの拡張子でファイルを弾く。
    #[test]
    fn rejects_cloud_file_urls_by_extension() {
        assert_eq!(
            cloud_location_for_url(
                "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Q1%20Report.xlsx"
            ),
            None
        );
        assert_eq!(
            cloud_location_for_url("https://www.dropbox.com/home/Projects/notes.txt"),
            None
        );
        // 拡張子らしくない長い末尾（8 文字超）はフォルダー扱いのまま。
        assert!(
            cloud_location_for_url("https://www.dropbox.com/home/2026.Quarterly").is_some(),
            "8 文字超の末尾は拡張子とみなさない"
        );
    }

    /// サービスの登録ルート（パスを持つ）は遷移対象。ホストのみの URL は対象外。
    ///
    /// `https://onedrive.live.com/` や `https://contoso-my.sharepoint.com/` は
    /// ブラウズできるフォルダーではなくサービスのトップページで、遷移させると列挙エラーに
    /// なる。ブラウザなら正しく開けるので従来経路へ落とす。
    #[test]
    fn treats_only_pathful_urls_as_folders() {
        assert!(cloud_location_for_url("https://www.dropbox.com/home").is_some());
        assert!(cloud_location_for_url("https://www.dropbox.com/").is_none());
        assert!(cloud_location_for_url("https://onedrive.live.com/").is_none());
        assert!(cloud_location_for_url("https://contoso-my.sharepoint.com/").is_none());
        assert!(cloud_location_for_url("https://contoso.sharepoint.com/").is_none());
        // `?id=` 付きのポータル URL は正規のパスへ解決されるので遷移できる。
        assert!(
            cloud_location_for_url("https://onedrive.live.com/?id=%2FDocuments%2FPhotos").is_some(),
            "`?id=` はパスへ解決されるので対象"
        );
    }
}
