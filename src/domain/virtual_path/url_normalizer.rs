use std::path::{Component, Path, PathBuf, Prefix};

/// https:// URL を **(クエリを除いた本体, `?` を含むクエリ)** に割る（#1795）。
///
/// 「どこからがクエリか」を決める**唯一の規則**。入力の正規化
/// （[`normalize_https_url_for_input`]）・表示の復号
/// （[`decode_https_url_path_for_display`]）・名前と `join`
/// （[`VirtualPathOps`](super::ops::VirtualPathOps)）・**FS 境界パスの連結と分解**
/// （[`join_child`] / [`split_child`]）が同じ答えを返すために共有する。
///
/// 境界パスまで同じ規則を通すのが #1804。ドメインの `join` だけ直しても、FS 境界の連結は
/// `VirtualPath` を通らない別の関数なので取り残される（#1753 と同型）。
///
/// [`join_child`]: crate::domain::fs_boundary_path::join_child
/// [`split_child`]: crate::domain::fs_boundary_path::split_child
///
/// # 規則
///
/// - **最初の生の `?` が境界**。名前の中の `?` は格納形でも表示形でも `%3F` のまま残る規約
///   （#1779 / #1793）があるので、裸の `?` は必ずクエリ境界。
/// - **`#` では割らない**。SharePoint / OneDrive / Dropbox はフォルダー名に `#` を置けるため、
///   `#` はパスの一部として扱い `%23` へエンコードする。フラグメントは扱わない。
///
/// # クエリはセグメントではない
///
/// OneDrive / SharePoint の格納 URL は**クエリを持ちうる**——共有リンク
/// （`/:f:/s/…?e=…`・`1drv.ms/f/s!…?e=…`）はトークンをクエリに持ち、Graph の
/// `GET /shares/{id}` は URL 全体を base64 したものを取るので落とせない（#1793 / #1795）。
/// そのぶん、パスとして読む側は**クエリを場所の接尾辞として扱い、最終セグメントの一部に
/// しない**。素で `rsplit('/')` すると名前が `Ec12345?e=abcd` になり、素で連結すると
/// `…?e=abcd/a.txt` というクエリの後ろに子が付いた URL ができる（#1795）。
///
/// Dropbox は格納時にクエリを落とす（#1788）ので本体しか来ないが、同じ規則を通す——
/// 3 バリアントで割り方を分けると、片方を直したときにもう片方が取り残される（#1753）。
pub(crate) fn split_https_url_query(url: &str) -> (&str, &str) {
    match url.find('?') {
        Some(pos) => (&url[..pos], &url[pos..]),
        None => (url, ""),
    }
}

/// ユーザー入力の https:// URL を正規化する。
/// エンコード済み・未エンコードのどちらの入力も受け入れ、
/// 各パスセグメントをデコードしてから再エンコードする（冪等性を保つ）。
/// クエリ文字列 (? 以降) はそのまま保持する。
/// `#` はパス内のフォルダー名の一部として扱い、`%23` にエンコードする。
///
/// **[`decode_https_url_path_for_display`] と対で使う。** あちらが表示（復号）、こちらが入力
/// （再エンコード）で、片方だけ変えると同じ場所の綴りが 2 通りに増え、別物として扱われる
/// （#1779）。
pub(super) fn normalize_https_url_for_input(url_str: &str) -> String {
    // **クエリを先に落としてから** host を切る（#1795）。逆順だと、クエリの中の `/` が
    // host / path の区切りに使われ、クエリの一部がパスとして書き換わる——実測で
    // `https://contoso.sharepoint.com?a=/x%20y` が `…?a=/x y` になっていた（パスを持たない
    // URL でのみ起きる。パスがあれば host 側の `/` が先に当たるため差は出ない）。
    // この順なら**クエリは一切書き換わらない**。
    let (body, query) = split_https_url_query(url_str);
    let rest = match body.strip_prefix("https://") {
        Some(r) => r,
        None => return url_str.to_string(),
    };
    // host と path を分離（最初の '/' で区切る）
    let (host, path_str) = if let Some(pos) = rest.find('/') {
        (&rest[..pos], &rest[pos..])
    } else {
        // パスなし（ホストのみ）
        return url_str.to_string();
    };
    // パスセグメントをデコードして再エンコード（decode→encode で冪等になる）
    let encoded_path = path_str
        .split('/')
        .map(|seg| {
            if seg.is_empty() {
                String::new()
            } else {
                let decoded = urlencoding::decode(seg)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| seg.to_string());
                urlencoding::encode(&decoded).into_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    format!("https://{}{}{}", host, encoded_path, query)
}

/// 格納済みの https:// URL を、アドレスバー・パンくずへ出す人間可読な綴りへ直す（#1779）。
/// 各パスセグメントをデコードし、ホストとクエリ文字列 (? 以降) はそのまま保持する。
///
/// **[`normalize_https_url_for_input`] の逆向きで、対で使う。** 表示だけを復号して入力側を
/// 揃えないと、アドレスバーの編集初期値（＝この戻り値）を無変更で Enter したときに別の値が
/// 生まれ、同じ場所が別物として扱われる。
///
/// クエリを落とさないのも同じ理由——落とすと打ち直しが別の場所を指す。**共有リンクは
/// トークンをクエリに持つ**（SharePoint の `/:f:/s/…?e=…`・`1drv.ms/f/s!…?e=…`）ので、
/// ここが落とすとトークンごと失われる（#1793）。
///
/// Dropbox・SharePoint・OneDrive の 3 つがこの関数を共有する。以前は SharePoint / OneDrive
/// だけ [`url::Url`] で組み直しており、素通しの復号とクエリ落ちを両方抱えていた（#1793）。
///
/// # 構造の区切りに化ける 3 文字はエスケープしたまま残す
///
/// デコードを素通しにすると変換が**全単射でなくなる**。読み手
/// （[`normalize_https_url_for_input`]）が特別扱いするのは `%`（エスケープの導入子）・
/// `/`（セグメント区切り）・`?`（クエリ境界）の 3 つで、名前の中のこれらを裸にすると
/// 打ち直しが**別の場所**を指す（PR #1792 レビュー P2）:
///
/// - `…/What%3Fnext` → 表示 `…/What?next` → 打ち直すと `next` がクエリになる。
/// - `…/a%2Fb` → 表示 `…/a/b` → 打ち直すと**存在しない階層が 1 段増える**。
/// - `…/a%2541b`（名前は `a%41b`）→ 表示 `…/a%41b` → 打ち直すと `aAb` になる。
///
/// そこでデコード後にこの 3 文字だけを `%XX` へ戻す。`%` を先に戻すのが要点で、後回しにすると
/// ここで足した `%3F` / `%2F` の `%` まで二重にエスケープしてしまう。
///
/// 代償は「名前に `%` `/` `?` を含むフォルダーだけアドレスバーの綴りが読みにくくなる」こと。
/// 空白・非 ASCII——つまり日常的に効く側——は素のまま出るので、可読性の目的は損なわれない。
/// パンくずは [`VirtualPath::file_name`](super::ops::VirtualPathOps::file_name) 由来なので
/// これらの名前でもデコード済みのまま出る（そちらは打ち直しの入口ではない）。
pub(super) fn decode_https_url_path_for_display(url_str: &str) -> String {
    // 切り方は `normalize_https_url_for_input` と同じ——クエリを先に落としてから host を切る。
    let (body, query) = split_https_url_query(url_str);
    let rest = match body.strip_prefix("https://") {
        Some(r) => r,
        None => return url_str.to_string(),
    };
    let Some(pos) = rest.find('/') else {
        // パスなし（ホストのみ）＝復号するものが無い。
        return url_str.to_string();
    };
    let (host, path_str) = (&rest[..pos], &rest[pos..]);
    let decoded_path = path_str
        .split('/')
        .map(|seg| {
            let decoded = urlencoding::decode(seg)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| seg.to_string());
            // `%` を最初に戻す（順序を変えると足した `%3F` / `%2F` を二重にエスケープする）。
            decoded
                .replace('%', "%25")
                .replace('?', "%3F")
                .replace('/', "%2F")
        })
        .collect::<Vec<_>>()
        .join("/");
    format!("https://{}{}{}", host, decoded_path, query)
}

/// OneDrive/SharePoint ポータルURLの `?id=` / `?viewid=` クエリパラメーターを解決して正規のURLを返す。
///
/// onedrive.live.com の場合:
///   `viewid` パラメーターは Graph API のアイテム ID であるため、
///   `https://onedrive.live.com/items/{viewid}` 形式の URL を返す。
///   `viewid` がない場合は `id` パラメーターからパスを構築する（フォールバック）。
///
/// その他の OneDrive/SharePoint URL:
///   `id` パラメーターのサーバー相対パスからパス形式 URL を構築する。
///   例: "https://tenant-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%2FDocuments%2FFolder1"
///       → Some("https://tenant-my.sharepoint.com/personal/user/Documents/Folder1")
///
/// `id` / `viewid` パラメーターがない場合は None を返す。
pub(super) fn resolve_onedrive_id_query(url_str: &str) -> Option<String> {
    let parsed = url::Url::parse(url_str).ok()?;
    let host = parsed.host_str()?;

    // onedrive.live.com: viewid はアイテム ID → items/{id} 形式で格納する
    if host == "onedrive.live.com" {
        let viewid = parsed
            .query_pairs()
            .find(|(k, _)| k == "viewid")
            .map(|(_, v)| v.into_owned());
        if let Some(vid) = viewid.filter(|v| !v.is_empty()) {
            return Some(format!("https://onedrive.live.com/items/{}", vid));
        }
    }

    // それ以外: id パラメーターからパスを構築する
    // query_pairs() は自動的にパーセントデコードする
    let id_value = parsed
        .query_pairs()
        .find(|(k, _)| k == "id")
        .map(|(_, v)| v.into_owned())?;
    // デコードされたパスをセグメント単位で再エンコードして URL を組み立てる。
    // デコードされた値をそのまま URL に埋め込むと、フォルダー名中の `#` や `?`
    // などが URL 構造文字として誤解釈される（例: `#` → フラグメント区切り）。
    let encoded_path = id_value
        .trim_start_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| urlencoding::encode(s).into_owned())
        .collect::<Vec<_>>()
        .join("/");
    if encoded_path.is_empty() {
        Some(format!("https://{}", host))
    } else {
        Some(format!("https://{}/{}", host, encoded_path))
    }
}

/// **デコード済みセグメント列**の `.` / `..` を解決する（#1794）。
///
/// `.` と空セグメントを落とし、`..` は 1 つ手前を取り除く（列の先頭を超える `..` は捨てる）。
///
/// # 判定はセグメント 1 個の全体で行う
///
/// 名前に `/` を含むセグメント（SharePoint / OneDrive の URL に `%2F` として現れうる）を
/// **ここで割ってはいけない**。割ると `a/b` という 1 つの名前が `a` + `b` の 2 段に化け、
/// 呼び出し元が書き戻すときに割り戻せない。列を受け取るのはそのため——`/` 連結の文字列を
/// 受け取る形にしたままだと、引数を作る側で既に潰れている。
///
/// `/` 区切りの文字列を持つ側（SFTP / FTP / WebDAV のサーバー絶対パスなど、`/` が本当に
/// 区切りである場所）は [`normalize_url_path`] を使う。規則そのものはここが単一ソース。
pub(super) fn normalize_url_segments<S: AsRef<str>>(segments: &[S]) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();
    for seg in segments {
        match seg.as_ref() {
            "." | "" => {}
            ".." => {
                result.pop();
            }
            s => result.push(s.to_string()),
        }
    }
    result
}

/// `/` 区切りのパス文字列の `.` / `..` を解決する（`/` が本当に区切りである場所むけ）。
///
/// 規則は [`normalize_url_segments`] が単一ソースで、ここは割って解決して連結し直すだけ。
pub(super) fn normalize_url_path(path: &str) -> String {
    normalize_url_segments(&path.split('/').collect::<Vec<_>>()).join("/")
}

/// スキーム付き URL（`archive://` / `box://` / `sftp://` 等）のボディから、冗長な末尾 `/` を
/// 取り除く。`scheme_prefix` は `://` までを含むスキーム部（`"archive://"` など）。
///
/// ユーザーが入力の末尾に付けた区切りは意味を持たないので削る。ただし **`archive://` に限り**、
/// 階層境界 `!/` を構成する `/` は境界そのものの一部なので 1 個だけ残す。削ると `!` が孤立し、
/// [`VirtualPath::from_string`](super::VirtualPath::from_string) の `split("!/")` が境界を
/// 見失って、アーカイブの中身ではなくアーカイブファイル自身の物理パスへ落ちる（#1203）。
///
/// `archive://` のボディ中の生の `!` が必ず境界であることは書き出し側の保証による。セグメント名に
/// 含まれる `!` は `%21` へパーセントエンコードして書き出す（`physical_to_url_body` /
/// `decode_segment`）。**この保証は `archive://` のボディにしか無い**ため、スキームを見ずに `!`
/// だけで判定してはいけない。たとえば `sftp://user@host/dir!/` の `!` はサーバー上のディレクトリ名の
/// 一部であり、末尾 `/` を残すと `parse_sftp` が `/dir!/` を保持して別のパスになる。
pub fn trim_url_body_trailing_slashes<'a>(scheme_prefix: &str, body: &'a str) -> &'a str {
    let trimmed = body.trim_end_matches('/');
    // 削った結果 `!` が末尾に露出したときだけ、境界の `/` を 1 個戻す。
    if scheme_prefix == super::ARCHIVE_URL_PREFIX
        && trimmed.len() < body.len()
        && trimmed.ends_with('!')
    {
        &body[..trimmed.len() + 1]
    } else {
        trimmed
    }
}

/// 文字列が `scheme://` 形式で始まるなら、そのスキーム名（`://` を含まない）を返す。
///
/// 「URL の形をしているか」を判定する**唯一の規則**。アドレスバー入力の正規化
/// （`normalize_address_input`）・疑似ルート判定（[`is_pseudo_root_path`]）・未知スキームの
/// 切り分け（`UnsupportedSchemeProvider`, #1302）が同じ答えを返すために共有する。判定が
/// 場所ごとに割れると、「入力としては URL 扱いなのに解決では物理パス扱い」のような食い違いが
/// そのままバグになる。
///
/// スキームは `[A-Za-z][A-Za-z0-9+.-]+` に一致し、**2 文字以上**でなければならない。
/// 1 文字を除くのはドライブレターと分けるためで、`C://Windows` は二重スラッシュの物理パス
/// （`C:\Windows`）であって `C` スキームの URL ではない。物理パスで `:` が現れるのは先頭の
/// ドライブレターだけなので、この 1 点で両者を分けられる。
///
/// 先頭からの一致になる（`\\server\share://x` のようにスキーム位置に `\` を含むものは
/// 文字種で弾かれる）。
pub fn url_scheme(s: &str) -> Option<&str> {
    let sep = s.find("://")?;
    let scheme = &s[..sep];
    if scheme.len() < 2 {
        return None;
    }
    let mut chars = scheme.chars();
    if !chars.next()?.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    Some(scheme)
}

/// `VirtualPath::Physical` に載るクラウド疑似ルート（`onedrive-root://` / `drives://` /
/// `cloud://` / `pinned://` / `sharepoint-root://` / `sharepoint-site://`）かどうか。
///
/// 判定は [`url_scheme`] に委ねる（`C://Windows` がドライブレター + 二重スラッシュの
/// 物理パスとして除かれる理由もそちら）。
pub fn is_pseudo_root_path(path: &Path) -> bool {
    url_scheme(&path.to_string_lossy()).is_some()
}

/// PathBuf を正規化するヘルパー関数。
///
/// - `.` を除去し、`..` を解決する（ルートを超える `..` はルートで止まる）
/// - ドライブ相対パス（`X:` / `X:foo` のようにルート区切り `\` を欠く形）を
///   ドライブルート基準の絶対パスへ揃える（`X:\` / `X:\foo`）
///
/// ドライブ相対パスは本来「そのドライブのカレントディレクトリ」を指すが、ファイラーは
/// ドライブごとのカレントを持たないためルートと解釈する。Explorer のアドレスバーと同じ
/// 挙動であり、`normalize_drive_letter_input` によるアドレスバー入力の補完とも一致する。
/// これを怠ると `X:` から `join` したパスが `X:name`（区切り無し）になり、一覧は正しく
/// 表示されるのに、そこから取ったパスを使う操作がすべて失敗する（#958）。
///
/// `onedrive-root://` 等のクラウド疑似ルート（[`is_pseudo_root_path`]）は、そのまま
/// components をたどると区切りが畳まれて `onedrive-root:` に壊れるため素通しする。
pub fn normalize_path_buf(path: &Path) -> PathBuf {
    if is_pseudo_root_path(path) {
        return path.to_path_buf();
    }
    // サーバーだけの UNC（`\\server`, #1489）は components だとルート + 1 名前に分解され、
    // 下の組み立てが `\server` へ畳んでしまう（先頭の `\\` を失い別の場所になる）。
    // `\\server` の綴りに揃えて返す（末尾区切り・`//` の表記ゆれもここで畳む）。
    if let Some(host) = super::unc_server_root(path) {
        return PathBuf::from(format!(r"\\{host}"));
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Prefix(prefix) => {
                normalized.push(component);
                // ドライブレター（`X:`）はルート区切りを含まないため、ここで補う。
                // 続く components に RootDir があっても push は冪等（`X:\` のまま）。
                //
                // 対象を `Prefix::Disk` に限るのは、区切りを省く `Path::join` の特例が
                // ドライブレター固有だから。`\\?\C:` や `\\?\UNC\server\share` も
                // components に `RootDir` を持たないが、`join` は区切りを入れるので
                // 補完は不要（足すと verbatim パスの表記を変えてしまう）。
                if matches!(prefix.kind(), Prefix::Disk(_)) {
                    normalized.push(Component::RootDir);
                }
            }
            _ => normalized.push(component),
        }
    }
    normalized
}
