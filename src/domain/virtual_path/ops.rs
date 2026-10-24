use super::DROPBOX_HOME_URL;
use super::VirtualPath;
use super::url_normalizer::{
    normalize_path_buf, normalize_url_path, normalize_url_segments, split_https_url_query,
};

/// Google Drive のルートフォルダー ID（API のエイリアス）。
const GOOGLE_DRIVE_ROOT_ID: &str = "root";
/// Box のルートフォルダー ID。
const BOX_ROOT_ID: &str = "0";
/// pCloud のルートフォルダー ID（種別の接頭辞込み）。
const PCLOUD_ROOT_ID: &str = "d0";

/// https:// URL 形式のクラウド（SharePoint / OneDrive / Dropbox）の**表示名**を返す（#1795）。
///
/// [`split_https_url_query`] で落とした本体の最終セグメントを URL デコードする
/// （例: `"Shared%20Documents"` → `"Shared Documents"`）。**クエリは名前ではない**ので
/// 先に落とす——素で `rsplit('/')` すると共有リンクの名前が `"Ec12345?e=abcd"` になり、
/// タブ・パンくずにトークンが出る（#1795）。
fn https_url_display_name(url: &str) -> Option<String> {
    let (body, _) = split_https_url_query(url);
    body.trim_end_matches('/').rsplit('/').next().map(|s| {
        urlencoding::decode(s)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| s.to_string())
    })
}

/// https:// URL 形式のクラウド（SharePoint / OneDrive / Dropbox）へ子を 1 段足す（#1795）。
///
/// セグメントはパーセントエンコードされた形で格納されるため、子名（デコード済みのファイル名）を
/// encode してから連結する。連結先は [`split_https_url_query`] で落とした**本体**で、クエリは
/// 末尾へ付け直す——素で末尾へ足すと `…?e=abcd/a.txt` という、クエリの後ろに子が付いた
/// URL ができる（#1795）。
fn https_url_join(url: &str, child: &str) -> String {
    let (body, query) = split_https_url_query(url);
    format!(
        "{}/{}{}",
        body.trim_end_matches('/'),
        urlencoding::encode(child),
        query
    )
}

/// パス操作の責務を定義するtrait
pub trait VirtualPathOps {
    /// 親パスを取得する
    fn parent(&self) -> Option<VirtualPath>;

    /// この場所自体が「ルート」か（＝項目として転送・改名の対象にできないか）を判定する。
    fn is_root_location(&self) -> bool;

    /// 子パスを結合する。**配下を持たない場所では `None`**（不透明な共有リンク、#1808）。
    fn join(&self, child: &str) -> Option<VirtualPath>;

    /// ファイル名（ディレクトリ名）を取得する
    fn file_name(&self) -> Option<String>;

    /// パスを正規化した新しいインスタンスを返す。`.` / `..` を解決し、Physical では
    /// ドライブ相対パス（`X:` / `X:foo`）をドライブルート基準へ揃える（`X:\` / `X:\foo`、#958）
    fn normalize(&self) -> VirtualPath;
}

impl VirtualPathOps for VirtualPath {
    fn parent(&self) -> Option<VirtualPath> {
        match self {
            Self::Physical(p) => {
                // 疑似ルートはセクション階層（#656）に沿って親を返す。PathBuf::parent() は
                // "xxx://" を 1 コンポーネント扱いして Some("") を返してしまうため、通常の
                // パス処理に入る前にガードする。判定は `normalize_path_buf` と同じ
                // `is_pseudo_root_path` を使い、`C://Windows` のような物理パスが疑似ルート扱い
                // されて親なしになるのを防ぐ。
                if super::is_pseudo_root_path(p) {
                    let s = p.to_string_lossy();
                    // クラウドサービスのトップは「クラウドドライブ」セクションへ、
                    // SharePoint サイトノードは SharePoint トップへ遡る（ツリー階層と一致）。
                    if s == "sharepoint-root://" || s == "onedrive-root://" {
                        Some(Self::Physical(std::path::PathBuf::from("cloud://")))
                    } else if s.starts_with("sharepoint-site://") {
                        Some(Self::Physical(std::path::PathBuf::from(
                            "sharepoint-root://",
                        )))
                    } else {
                        // セクション見出し自体（drives:// / cloud://）やプレースホルダーに親はない。
                        None
                    }
                } else if super::is_wsl_distro_root(p) {
                    // WSL ディストリビューションの共有ルート（`\\wsl.localhost\Ubuntu`）の親は
                    // 「WSL」セクション（#658）。`Path::parent()` は UNC 共有ルートに対して
                    // `None` を返すため、下の判定順が逆だとパンくず・ツリー同期が WSL を
                    // 一般の UNC 共有ルート（下の分岐、親なし）扱いにしてしまう。
                    Some(Self::Physical(std::path::PathBuf::from("wsl://")))
                } else if super::unc_server_root(p).is_some() {
                    // サーバーだけの `\\HOST`（#1489）の親はツリー末尾の「ネットワーク」ノード。
                    // `Path::parent()` は `\\HOST` に対しても `\` 相当を返すので、必ず
                    // `p.parent()` より前で捌く（後ろだとルート `\` へ上がってしまう）。
                    Some(Self::Shell(super::NETWORK_SHELL_PARSING_NAME.to_string()))
                } else if let Some(parent) = p.parent() {
                    Some(Self::Physical(parent.to_path_buf()))
                } else if let Some((server, _share)) = super::unc_share_parts(p) {
                    // 一般の UNC 共有ルート（`\\server\share`）の親は、その共有を持つサーバー
                    // `\\server`（#1489。#2107 では親なしだった）。`Path::parent()` は共有ルートで
                    // `None` を返すが、`drives://` はドライブレターしか含まない「偽の階層」
                    // なのでそちらへは繋がない。`\\server` の親は上の分岐でネットワークノードへ
                    // 繋がる。
                    //
                    // サーバー名は `Prefix::UNC | VerbatimUNC` の server 部から取る。文字列では
                    // なく `Prefix` 種別で見るので `//server/share` も `\\サーバー\共有` も
                    // `\\?\UNC\server\share` も同じ枝に乗る。
                    Some(Self::Physical(std::path::PathBuf::from(format!(
                        r"\\{server}"
                    ))))
                } else if p.is_absolute() && p.components().next().is_some() {
                    // ドライブ直下（C:\ 等）の親は「ドライブ」セクション（#656）
                    Some(Self::Physical(std::path::PathBuf::from("drives://")))
                } else {
                    None
                }
            }
            Self::Archive {
                archive_path,
                internal_path,
            } => {
                if self.is_archive_root() {
                    // ルート（圧縮ファイル自体）の親は、圧縮ファイルが置かれている場所。
                    // archive_path が Physical ならそのディレクトリ、Archive（ネスト）なら
                    // 親アーカイブ内のディレクトリへ再帰的に遡る。
                    // 判定は `is_archive_root()` と共有する（#2174）。
                    archive_path.parent()
                } else {
                    // 圧縮ファイル内の親へ移動
                    let parent_internal = internal_path.parent().map(|p| p.to_path_buf());
                    match parent_internal {
                        Some(p) if p.as_os_str().is_empty() => {
                            // 圧縮ファイルのルートへ
                            Some(Self::Archive {
                                archive_path: archive_path.clone(),
                                internal_path: std::path::PathBuf::new(),
                            })
                        }
                        Some(p) => Some(Self::Archive {
                            archive_path: archive_path.clone(),
                            internal_path: p,
                        }),
                        None => {
                            // 内部パスが空でないのに親がない場合はルートへ（通常ここには来ないはずだが）
                            Some(Self::Archive {
                                archive_path: archive_path.clone(),
                                internal_path: std::path::PathBuf::new(),
                            })
                        }
                    }
                }
            }
            Self::Shell(s) => {
                // Shellパスの階層（バックスラッシュ区切り）がある場合に親を返す
                if let Some(pos) = s.rfind('\\') {
                    if pos > 0 {
                        Some(Self::Shell(s[..pos].to_string()))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            Self::GoogleDrive { segments } => {
                if segments.len() <= 1 {
                    // ルートの親は「クラウドドライブ」セクション（#656、ツリー階層と一致）
                    Some(Self::Physical(std::path::PathBuf::from("cloud://")))
                } else {
                    let mut parent_segments = segments.clone();
                    parent_segments.pop();
                    Some(Self::GoogleDrive {
                        segments: parent_segments,
                    })
                }
            }
            Self::Box { segments } => {
                if segments.len() <= 1 {
                    // ルートの親は「クラウドドライブ」セクション（#656、ツリー階層と一致）
                    Some(Self::Physical(std::path::PathBuf::from("cloud://")))
                } else {
                    let mut parent_segments = segments.clone();
                    parent_segments.pop();
                    Some(Self::Box {
                        segments: parent_segments,
                    })
                }
            }
            Self::PCloud { segments } => {
                if segments.len() <= 1 {
                    // ルートの親は「クラウドドライブ」セクション（#656、ツリー階層と一致）
                    Some(Self::Physical(std::path::PathBuf::from("cloud://")))
                } else {
                    let mut parent_segments = segments.clone();
                    parent_segments.pop();
                    Some(Self::PCloud {
                        segments: parent_segments,
                    })
                }
            }
            // 共有リンクに**上位階層は無い**（#1796 / #1806）。`/:f:/s/Team/Ec12345?e=…` も
            // `…/scl/fo/abc123/x?rlkey=…` も不透明な locator であって、`:f:` はライブラリ名でも
            // `s` / `Team` / `scl` / `fo` はフォルダーでもない。
            // 下の 2 枝はこれを構造として割るので、素通しすると `%3Af%3A` へ壊れた上に
            // トークンを落とした URL——**開くことも共有リンクと判別することもできない値**——を
            // 「親」として返してしまう。招待された相手が上位を見られる保証も無いので、
            // サイトルートを推測して落とすのでもなく `None` を返す。
            //
            // 一覧が成功した後のパスは `SharingUrlResolver` が正規 URL へ差し替える（#772）ので、
            // 「上へ」が使えなくなるわけではない。ここで守るのは差し替え前／失敗時の綴り。
            // 一覧の `..` 行も解決済み URL から作られる（`sharepoint_filesystem/sharing.rs`）。
            //
            // **`Some(self.clone())` にしてはいけない**——`ancestor_chain` が `parent()` を
            // 辿るループなので、自分自身を返すと無限ループになる。
            Self::SharePoint { .. } | Self::OneDrive { .. } | Self::Dropbox { .. }
                if self.is_opaque_sharing_location() =>
            {
                None
            }
            Self::SharePoint { url } => {
                let (site_url, library, mut item_segments) = Self::parse_sharepoint_url_parts(url)?;
                // ライブラリルートからは上に行けない。
                item_segments.pop()?;
                // 最後の 1 段を落とすだけ。**セグメント列のまま落とす**ので、名前に `/` を
                // 含む項目（`a%2Fb`）でも実在しない中間フォルダーを親にしない（#1794）。
                // 列が空になればライブラリルートへ落ちる。
                Some(Self::SharePoint {
                    url: Self::build_sharepoint_url(&site_url, &library, &item_segments),
                })
            }
            Self::Dropbox { url } => {
                if url == DROPBOX_HOME_URL {
                    // ルートの親は「クラウドドライブ」セクション（#656、ツリー階層と一致）
                    return Some(Self::Physical(std::path::PathBuf::from("cloud://")));
                }
                if let Some(pos) = url.rfind('/') {
                    let parent_url = &url[..pos];
                    if parent_url.len() < DROPBOX_HOME_URL.len() {
                        Some(Self::Dropbox {
                            url: DROPBOX_HOME_URL.to_string(),
                        })
                    } else {
                        Some(Self::Dropbox {
                            url: parent_url.to_string(),
                        })
                    }
                } else {
                    None
                }
            }
            Self::OneDrive { url } => {
                let parsed = url::Url::parse(url).ok()?;
                let host = parsed.host_str()?.to_string();
                let segments: Vec<String> = parsed
                    .path_segments()?
                    .map(|s| {
                        urlencoding::decode(s)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| s.to_string())
                    })
                    .filter(|s| !s.is_empty())
                    .collect();

                if host.contains("-my.sharepoint.com") {
                    // Business: /personal/{username}/{item...}
                    // segments[0]="personal", segments[1]=username, segments[2..]=item_path
                    // ルートは segments.len() <= 3（Documents フォルダーまで）
                    if segments.len() <= 3 {
                        None
                    } else {
                        // デコード済みセグメントを再エンコードして URL を構築する。
                        // デコード後の値をそのまま使うと `#` や `?` が URL 構造文字として
                        // 誤解釈されるため、セグメント単位でパーセントエンコードする。
                        let parent_path = segments[..segments.len() - 1]
                            .iter()
                            .map(|s| urlencoding::encode(s).into_owned())
                            .collect::<Vec<_>>()
                            .join("/");
                        Some(Self::OneDrive {
                            url: format!("https://{}/{}", host, parent_path),
                        })
                    }
                } else {
                    // Consumer: ドライブルートは `https://onedrive.live.com`（0 段）で、
                    // `/Documents` はルート直下の普通のフォルダー（#2790。1 段をルートと
                    // 仮定していたため、直下の項目が親なし＝ルート扱いになり削除・転送を
                    // 拒否していた）。ブラウザーの `?id=` を展開した `/personal/{cid}/…` は
                    // `personal/{cid}` までがドライブの入れ物——FS 側の `url_prefix` 解決
                    // （`onedrive_filesystem.rs`）と同じ境界に揃える。ドライブ直下に
                    // `personal` という名前の実フォルダーがあると、その配下も入れ物に読む
                    // （綴りから区別できない既知の曖昧さ。FS 側も同じくドライブルートへ解く
                    // ので、ここだけ 1 項目として扱うと操作がドライブルートへ飛ぶ）。
                    let root_len = if segments.first().map(String::as_str) == Some("personal")
                        && segments.len() >= 2
                    {
                        2
                    } else {
                        0
                    };
                    if segments.len() <= root_len {
                        None
                    } else {
                        // デコード済みセグメントを再エンコードして URL を構築する。
                        let parent_path = segments[..segments.len() - 1]
                            .iter()
                            .map(|s| urlencoding::encode(s).into_owned())
                            .collect::<Vec<_>>()
                            .join("/");
                        // ルート直下の親はドライブルートそのもの。末尾 `/` を付けずに
                        // ツリー・一覧が載せる綴り（`https://onedrive.live.com`）へ揃える。
                        let url = if parent_path.is_empty() {
                            format!("https://{host}")
                        } else {
                            format!("https://{host}/{parent_path}")
                        };
                        Some(Self::OneDrive { url })
                    }
                }
            }
            Self::Sftp {
                host,
                port,
                user,
                path,
            } => {
                // サーバー上の POSIX 絶対パスの親。ルート `/` に親は無い。
                if path == "/" || path.is_empty() {
                    None
                } else {
                    let trimmed = path.trim_end_matches('/');
                    let parent_path = match trimmed.rfind('/') {
                        // 直下（`/foo`）の親はルート `/`
                        Some(0) | None => "/".to_string(),
                        Some(pos) => trimmed[..pos].to_string(),
                    };
                    Some(Self::Sftp {
                        host: host.clone(),
                        port: *port,
                        user: user.clone(),
                        path: parent_path,
                    })
                }
            }
            Self::Ftp {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // サーバー上の POSIX 絶対パスの親。ルート `/` に親は無い。
                if path == "/" || path.is_empty() {
                    None
                } else {
                    let trimmed = path.trim_end_matches('/');
                    let parent_path = match trimmed.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(pos) => trimmed[..pos].to_string(),
                    };
                    Some(Self::Ftp {
                        host: host.clone(),
                        port: *port,
                        user: user.clone(),
                        path: parent_path,
                        secure: *secure,
                    })
                }
            }
            Self::WebDav {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // サーバー上の絶対パスの親。ルート `/` に親は無い。
                if path == "/" || path.is_empty() {
                    None
                } else {
                    let trimmed = path.trim_end_matches('/');
                    let parent_path = match trimmed.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(pos) => trimmed[..pos].to_string(),
                    };
                    Some(Self::WebDav {
                        host: host.clone(),
                        port: *port,
                        user: user.clone(),
                        path: parent_path,
                        secure: *secure,
                    })
                }
            }
            Self::S3 {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // `/バケット/キー` の親。ルート `/`（バケット一覧）に親は無い。
                // バケット直下（`/bucket`）の親はルート＝バケット一覧になる。
                if path == "/" || path.is_empty() {
                    None
                } else {
                    let trimmed = path.trim_end_matches('/');
                    let parent_path = match trimmed.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(pos) => trimmed[..pos].to_string(),
                    };
                    Some(Self::S3 {
                        host: host.clone(),
                        port: *port,
                        user: user.clone(),
                        path: parent_path,
                        secure: *secure,
                    })
                }
            }
            Self::Seafile {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // `/repo_id/パス` の親。ルート `/`（ライブラリ一覧）に親は無い。
                // ライブラリ直下（`/repo_id`）の親はルート＝ライブラリ一覧になる。
                if path == "/" || path.is_empty() {
                    None
                } else {
                    let trimmed = path.trim_end_matches('/');
                    let parent_path = match trimmed.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(pos) => trimmed[..pos].to_string(),
                    };
                    Some(Self::Seafile {
                        host: host.clone(),
                        port: *port,
                        user: user.clone(),
                        path: parent_path,
                        secure: *secure,
                    })
                }
            }
            Self::Mega { user, path } => {
                // `/<h>/<h>` の親は末尾区間を落とした文字列。ルート `/`（Cloud Drive）に親は無い。
                // 区間は名前でなくノードハンドルなので、文字列の操作だけで親になる。
                if path == "/" || path.is_empty() {
                    None
                } else {
                    let trimmed = path.trim_end_matches('/');
                    let parent_path = match trimmed.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(pos) => trimmed[..pos].to_string(),
                    };
                    Some(Self::Mega {
                        user: user.clone(),
                        path: parent_path,
                    })
                }
            }
            Self::Wpd { device, path } => {
                // デバイスのルート `/` の親は「デバイス」セクション見出し（#1401）。ツリーの階層
                // （見出し → 各デバイス）と一致させる。それ以外は末尾 1 段を落とす。
                let trimmed = path.trim_end_matches('/');
                if trimmed.is_empty() {
                    Some(Self::Physical(std::path::PathBuf::from(
                        super::DEVICES_URL_PREFIX,
                    )))
                } else {
                    let parent_path = match trimmed.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(pos) => trimmed[..pos].to_string(),
                    };
                    Some(Self::Wpd {
                        device: device.clone(),
                        path: parent_path,
                    })
                }
            }
            // 検索結果の親は検索を開始したフォルダー（base）
            Self::Search { base, .. } => Some((**base).clone()),
            // タグ集約の親は「タグ」セクション見出し（#1318）。ツリーの階層
            // （見出し → 各タグ）と一致させる——クラウドサービスのトップが `cloud://` を
            // 親に返すのと同じ扱いで、`..`（上へ）・パンくず・ツリー同期がそのまま揃う。
            Self::TagQuery { .. } => Some(Self::Physical(std::path::PathBuf::from(
                super::TAG_URL_PREFIX,
            ))),
        }
    }

    /// この場所自体が「ルート」か（#1164）。真なら**項目として転送できない**——
    /// ドライブ／クラウドサービスのルート／セクション見出しは、その中身を持つ入れ物であって
    /// 親の中の 1 項目ではないため、コピー・移動の転送元にできない。
    ///
    /// [`parent`](VirtualPathOps::parent) の `None` では代用できない。GD / Box / Dropbox の
    /// ルートは**ツリー階層に合わせて** `cloud://` を親として返す（`sharepoint-site://` も
    /// `sharepoint-root://` を返す）ので、`parent().is_none()` はこれらを取りこぼす。
    /// 逆に SharePoint / OneDrive / 接続型 FS はルートで `None` を返すため、そこは委譲できる。
    ///
    /// ID ベース（GD / Box）は**セグメント数ではなくルート ID との一致**で判定する。
    /// 一覧の項目パス（`gdrive://{id}`）を `from_string` で復元すると親チェーンを失って
    /// セグメントが 1 つになるため、段数で判定すると**あらゆる GD / Box 項目**がルート扱いに
    /// なってしまう。
    fn is_root_location(&self) -> bool {
        match self {
            Self::Physical(p) => {
                // セクション見出し（`drives://` / `cloud://` …）とクラウド疑似ルート
                // （`sharepoint-root://` / `sharepoint-site://` / `onedrive-root://`）。
                super::is_pseudo_root_path(p)
                    // ドライブルート（`C:\`）と UNC 共有ルート（WSL ディストロ含む）。
                    || (p.is_absolute() && p.parent().is_none())
                    // サーバーだけの `\\HOST`（#1489）。std では相対扱いで上の判定を抜けるが、
                    // 共有ルートと同じく入れ物であって項目ではない（削除・改名・転送の対象外）。
                    || super::unc_server_root(p).is_some()
            }
            Self::GoogleDrive { segments } => segments
                .last()
                .is_none_or(|(id, _)| id == GOOGLE_DRIVE_ROOT_ID),
            Self::Box { segments } => segments.last().is_none_or(|(id, _)| id == BOX_ROOT_ID),
            Self::PCloud { segments } => segments
                .last()
                .is_none_or(|(id, _)| id == PCLOUD_ROOT_ID),
            // 共有リンクは「リンク 1 本で開いた入れ物そのもの」で、親の中の 1 項目ではない
            // （#1806。`parent()` が `None` を返すのと対）。SharePoint / OneDrive の共有リンクが
            // `parent().is_none()` 経由でルートになるのと同じ位置へ揃える。
            Self::Dropbox { url } => url == DROPBOX_HOME_URL || Self::is_dropbox_sharing_url(url),
            // ルートで `parent()` が `None` を返す系（SharePoint ライブラリルート /
            // OneDrive ドライブルート / サーバー絶対パスの `/`）。
            //
            // S3 でルートに当たるのは `/`（バケット一覧）だけ。個々のバケット（`/bucket`）は
            // 一覧の中の 1 項目なので**ここでは弾かない** — ローカルへのダウンロードは
            // 通してよく、S3 内へのコピー（バケット作成が要る）だけを FS 側の
            // `create_dir` が明示エラーで止める。
            Self::SharePoint { .. }
            | Self::OneDrive { .. }
            | Self::Sftp { .. }
            | Self::Ftp { .. }
            | Self::WebDav { .. }
            | Self::S3 { .. }
            // Seafile も S3 と同型: ルートは `/`（ライブラリ一覧）だけで、ライブラリ（`/repo_id`）は
            // 一覧の中の 1 項目（ライブラリ自体の作成・削除・改名は FS 側が明示エラーで止める）。
            // MEGA も同型（ルートは Cloud Drive の `/` だけ。直下のノードは一覧の中の 1 項目）。
            | Self::Seafile { .. }
            | Self::Mega { .. } => self.parent().is_none(),
            // WPD は `parent()` が常にある（ルートの親は `devices://` 見出し）ので、
            // 「ルート」はデバイスのルート `/` で見る。ストレージ（`/内部共有ストレージ`）は
            // 一覧の中の 1 項目で、ここでは弾かない（Seafile のライブラリと同型）。
            Self::Wpd { path, .. } => path.trim_end_matches('/').is_empty(),
            // アーカイブのルートは「圧縮ファイルそのもの」＝親フォルダーの中の 1 項目なので
            // 転送できる。シェル名前空間・検索結果も入れ物ではない。
            //
            // タグ集約（`tag://{id}`）も入れ物ではない。**見出し `tag://` のほうは
            // `Physical` の疑似ルート**なので、上の `Physical` の枝が `is_pseudo_root_path`
            // で拾ってルート扱いにする（＝転送元にできない）。ここで扱うのは集約側だけ。
            Self::Archive { .. } | Self::Shell(_) | Self::Search { .. } | Self::TagQuery { .. } => {
                false
            }
        }
    }

    fn join(&self, child: &str) -> Option<VirtualPath> {
        // 共有リンクに**配下は無い**（#1808）。`/:f:/s/Team/Ec12345?e=…` は不透明な locator
        // であって、子を連結できるパス URL ではない。下の 3 枝（SharePoint / OneDrive /
        // Dropbox）はこれをパス URL として扱うので、素通しすると
        // `…/Ec12345/a.txt?e=abcd`——**綴りは整っているのに解決できない値**——を作る。
        // しかもその値は `is_sharepoint_sharing_url` の判定に一致し続けるため、FS は
        // 解決済みの item ではなく「別の共有 URL」として `/shares/{id}` へ投げる。
        //
        // **トークンを落とす形にしてはいけない。** 判定が偽になり、解決できない URL が
        // 「解決できる通常の項目パス」として API へ行く——いまより悪くなる。直しは綴りを
        // 変えることではなく、**綴りを作らないこと**。
        //
        // 先に canonical な item へ解決してから連結する、という形も採れない。一覧が成功した
        // タブのパスは `SharingUrlResolver` が正規 URL へ差し替える（#772）ので、ここへ
        // 共有リンクが来るのは**一覧が成功していないとき**だけ——`resolve_canonical_path` の
        // キャッシュを埋めるのは `list_sharing_url` だけなので、そのとき解決材料は無い。
        //
        // `parent()` が同じ理由で `None` を返すのと対（#1796）。一覧の行から子を導く経路は
        // `None` を「行のパスが正」で吸収する（`child_for_listing_item` /
        // `child_location_of`）——共有リンク経由の一覧の行は Graph の `webUrl` を持っており、
        // それ自体が完全なロケーションになっている。
        if self.is_opaque_sharing_location() {
            return None;
        }
        Some(match self {
            Self::Physical(p) => Self::Physical(p.join(child)),
            Self::Archive {
                archive_path,
                internal_path,
            } => Self::Archive {
                archive_path: archive_path.clone(),
                internal_path: internal_path.join(child),
            },
            Self::Shell(s) => {
                // Combining strings directly is generally unsafe for Shell parsing names, unless appropriately constructed.
                // Assuming child is a parsing name relative to the current shell item.
                Self::Shell(format!("{}\\{}", s, child))
            }
            // https:// URL 形式のクラウド 3 種は同じ規則で連結する（[`https_url_join`]）。
            Self::SharePoint { url } => Self::SharePoint {
                url: https_url_join(url, child),
            },
            Self::OneDrive { url } => Self::OneDrive {
                url: https_url_join(url, child),
            },
            Self::Dropbox { url } => Self::Dropbox {
                url: https_url_join(url, child),
            },
            Self::GoogleDrive { segments } => {
                let mut new_segments = segments.clone();
                new_segments.push((child.to_string(), String::new()));
                Self::GoogleDrive {
                    segments: new_segments,
                }
            }
            Self::Box { segments } => {
                let mut new_segments = segments.clone();
                new_segments.push((child.to_string(), String::new()));
                Self::Box {
                    segments: new_segments,
                }
            }
            Self::PCloud { segments } => {
                let mut new_segments = segments.clone();
                new_segments.push((child.to_string(), String::new()));
                Self::PCloud {
                    segments: new_segments,
                }
            }
            Self::Sftp {
                host,
                port,
                user,
                path,
            } => {
                // サーバー上の POSIX 絶対パスへ子名を連結する。
                let base = path.trim_end_matches('/');
                Self::Sftp {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("{}/{}", base, child),
                }
            }
            Self::Ftp {
                host,
                port,
                user,
                path,
                secure,
            } => {
                let base = path.trim_end_matches('/');
                Self::Ftp {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("{}/{}", base, child),
                    secure: *secure,
                }
            }
            Self::WebDav {
                host,
                port,
                user,
                path,
                secure,
            } => {
                let base = path.trim_end_matches('/');
                Self::WebDav {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("{}/{}", base, child),
                    secure: *secure,
                }
            }
            Self::S3 {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // ルート直下なら子はバケット、それ以外はキーの 1 セグメント。
                let base = path.trim_end_matches('/');
                Self::S3 {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("{}/{}", base, child),
                    secure: *secure,
                }
            }
            Self::Seafile {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // ルート直下なら子はライブラリ（repo_id）、それ以外はライブラリ内パスの 1 セグメント。
                let base = path.trim_end_matches('/');
                Self::Seafile {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("{}/{}", base, child),
                    secure: *secure,
                }
            }
            // 名前でなく**ハンドルを置く**契約（境界パスの区間はノードハンドル）。名前から子の
            // ハンドルは決まらないので、行からは `child_for_listing_item` / `child_location_of`
            // （行の境界パスを使う）で組むこと。ここは新規ファイルの宛先（最後の区間がこれから作る
            // 名前）を合成するジョブ層の `join_child` 用（`resolve_for_write` が読む）。
            Self::Mega { user, path } => {
                let base = path.trim_end_matches('/');
                Self::Mega {
                    user: user.clone(),
                    path: format!("{}/{}", base, child),
                }
            }
            Self::Wpd { device, path } => {
                let base = path.trim_end_matches('/');
                Self::Wpd {
                    device: device.clone(),
                    path: format!("{}/{}", base, child),
                }
            }
            // **名前を基点の直下に置く**（`parent()` が基点を返すのと対）。検索ビューを
            // 「基点に居る」とみなす入口（#2249 時点では、移動先ダイアログへの相対名の直打ちと
            // 新規フォルダーの予定パス `plan_move_into_new_dir`）が頼る契約。
            //
            // **行の所在はここでは組めない。** 検索結果の行は基点より深い階層にも、`in:` の
            // 別起点（#1400）の下にもあるので、`current.join(&item.name)` は基点直下という
            // 別の場所を指す（#1715 で実際に踏んだ）。行からは `child_for_listing_item` /
            // `child_location_of` で組むこと——どちらも先頭で検索を基点からの復元へ振り分ける。
            //
            // 基点が配下を持たない場所（共有リンク）なら、そちらの `None` がそのまま伝わる。
            Self::Search { base, .. } => return base.join(child),
            // タグ集約に「配下」は無い。並ぶ項目は**あらゆる場所の実体**で、行の
            // `item.path` 自体が完全なロケーションなので、名前を連ねるのではなく
            // そのまま復元する（`is_synthetic_listing` が正規 URL の導出をここへ
            // 落とさないようにしてあるが、`join` 単体で呼ばれても壊れない形にしておく）。
            Self::TagQuery { .. } => VirtualPath::from_string(child),
        })
    }

    fn file_name(&self) -> Option<String> {
        match self {
            // WSL の共有ルート（`\\wsl.localhost\Ubuntu`）は `Path::file_name()` が `None` に
            // なるため、フレンドリ名（ディストリビューション名）へフォールバックする。
            // 無いとパンくずの末尾が生の UNC 文字列になる（#658）。
            //
            // サーバーだけの `\\HOST`（#1489）は `Path::file_name()` が既にホスト名を返す
            // （`file_name_of_server_root_is_host` が固定）。
            //
            // 一般の UNC 共有ルート（`\\server\share`）は `C:\` と同じく `None` のまま変えない
            // （#2107）。消費側（パンくずの `segment_label` / タブ名は FS の `get_display_name` /
            // ジャンプリスト等）はここが `None` のとき `address_bar_path()` へフォールバックして
            // `\\server\share` を出すので、ここで `server\share` のような別綴りを作らない。
            Self::Physical(p) => p
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .or_else(|| super::wsl_distro_name(p)),
            Self::Archive {
                archive_path,
                internal_path,
            } => {
                if internal_path.as_os_str().is_empty() {
                    // ルート（圧縮ファイル自体）の表示名は圧縮ファイル名（xxx.zip）。
                    // archive_path が Physical / Archive どちらでも file_name() で取得できる。
                    archive_path.file_name()
                } else {
                    internal_path
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                }
            }
            Self::Shell(s) => {
                // 簡易的に最後のバックスラッシュ以降をファイル名（表示名）として扱う
                // 正確にはCOMが必要
                s.rsplit('\\').next().map(|n| n.to_string())
            }
            Self::GoogleDrive { segments } => segments.last().map(|(id, name)| {
                if name.is_empty() {
                    if id == "root" {
                        "Google Drive".to_string()
                    } else {
                        id.clone()
                    }
                } else {
                    name.clone()
                }
            }),
            Self::Box { segments } => segments.last().map(|(id, name)| {
                if name.is_empty() {
                    if id == "0" {
                        "Box".to_string()
                    } else {
                        id.clone()
                    }
                } else {
                    name.clone()
                }
            }),
            Self::PCloud { segments } => segments.last().map(|(id, name)| {
                if name.is_empty() {
                    if id == PCLOUD_ROOT_ID {
                        "pCloud".to_string()
                    } else {
                        id.clone()
                    }
                } else {
                    name.clone()
                }
            }),
            // https:// URL 形式のクラウド 3 種は同じ規則で名前を取る（[`https_url_display_name`]）。
            Self::SharePoint { url } | Self::OneDrive { url } => https_url_display_name(url),
            Self::Dropbox { url } => {
                if url == DROPBOX_HOME_URL {
                    Some("Dropbox".to_string())
                } else {
                    https_url_display_name(url)
                }
            }
            Self::Sftp { host, path, .. }
            | Self::Ftp { host, path, .. }
            | Self::WebDav { host, path, .. }
            // S3 も同型。ルート `/`（バケット一覧）の表示名はエンドポイントのホスト名。
            // Seafile も同型（ライブラリ直下の名前は repo_id。表示名は FS の get_display_name が担う）。
            | Self::S3 { host, path, .. }
            | Self::Seafile { host, path, .. } => {
                let trimmed = path.trim_end_matches('/');
                if trimmed.is_empty() {
                    // サーバールート `/` の表示名はホスト名（タブ名等に使う）。
                    Some(host.clone())
                } else {
                    trimmed.rsplit('/').next().map(|s| s.to_string())
                }
            }
            // MEGA の区間はノードハンドルで名前ではない（表示名は FS の get_display_name が担う）。
            // ルート `/` はログイン名（空ならサービス名）。
            Self::Mega { user, path } => {
                let trimmed = path.trim_end_matches('/');
                if trimmed.is_empty() {
                    Some(if user.is_empty() {
                        "mega.nz".to_string()
                    } else {
                        user.clone()
                    })
                } else {
                    trimmed.rsplit('/').next().map(|s| s.to_string())
                }
            }
            // WPD のルート `/` の表示名はデバイス名、それ以外は末尾の区間。
            Self::Wpd { device, path } => {
                let trimmed = path.trim_end_matches('/');
                if trimmed.is_empty() {
                    Some(device.clone())
                } else {
                    trimmed.rsplit('/').next().map(|s| s.to_string())
                }
            }
            // タブ名等に使う名前は検索条件の Omnibar 表記（表示文言の整形は FS の
            // get_display_name が担う）。term だけの条件なら検索語そのものになり、
            // 検索語なしの条件（`type:image` 等）でも名前が空にならない。
            Self::Search { query, .. } => Some(query.to_omnibar_text()),
            // タグ集約の表示名は**パスから導けない**。URL が持つのは安定 ID（`t1`）だけで、
            // 名前は改名で変わる別の属性だから（#1317 が ID 参照にした理由そのもの）。
            // `t1` をそのまま返すと、タブにもパンくずにも意味のない文字列が出る。名前を
            // 供給するのは定義表を見られる FS の `get_display_name` の役目で、そちらが
            // 応えられなければ `address_bar_path()`（`tag://t1`）へフォールバックする。
            Self::TagQuery { .. } => None,
        }
    }

    fn normalize(&self) -> VirtualPath {
        match self {
            // `onedrive-root://` 等のクラウド疑似ルートの素通しは `normalize_path_buf`
            // 側が担う（この関数を経由しない infrastructure からの呼び出しも守るため）。
            Self::Physical(p) => Self::Physical(normalize_path_buf(p)),
            Self::Archive {
                archive_path,
                internal_path,
            } => Self::Archive {
                archive_path: Box::new(archive_path.normalize()),
                internal_path: normalize_path_buf(internal_path),
            },
            Self::Shell(s) => Self::Shell(s.clone()),
            Self::GoogleDrive { .. }
            | Self::Dropbox { .. }
            | Self::Box { .. }
            | Self::PCloud { .. } => self.clone(),
            // 共有リンク（`/:f:/s/…`・`/:f:/g/…`・`1drv.ms/…`）は構造を解釈せず素通しする。
            // 下の 2 枝はパスセグメントを割って書き戻すので、通すと `:f:` がライブラリ名／
            // 通常のセグメントと誤解釈されて `%3Af%3A` に壊れ、`?e=…` トークンも消える。
            // 判定は `parent()` と同じ合流点の述語 1 本（#1796）。
            Self::SharePoint { .. } | Self::OneDrive { .. }
                if self.is_opaque_sharing_location() =>
            {
                self.clone()
            }
            Self::SharePoint { url } => {
                if let Some((site_url, library, item_segments)) =
                    Self::parse_sharepoint_url_parts(url)
                {
                    Self::SharePoint {
                        url: Self::build_sharepoint_url(
                            &site_url,
                            &library,
                            &normalize_url_segments(&item_segments),
                        ),
                    }
                } else {
                    self.clone()
                }
            }
            Self::OneDrive { url } => {
                if let Ok(parsed) = url::Url::parse(url) {
                    let host = match parsed.host_str() {
                        Some(h) => h.to_string(),
                        None => return self.clone(),
                    };
                    // パスセグメントをデコードして正規化（`.` / `..` 解決）した後、
                    // 再度エンコードして URL を組み立てる。
                    // デコードした値をそのまま URL に埋め込むと `#` や `?` など
                    // URL 構造文字が誤解釈されるため、セグメント単位でエンコードする。
                    let path_segs: Vec<String> = parsed
                        .path_segments()
                        .map(|segs| {
                            segs.map(|s| {
                                urlencoding::decode(s)
                                    .map(|c| c.into_owned())
                                    .unwrap_or_else(|_| s.to_string())
                            })
                            .filter(|s| !s.is_empty())
                            .collect()
                        })
                        .unwrap_or_default();
                    // `.` / `..` の解決は**セグメント列のまま**行う。連結してから割り直すと、
                    // 名前に `/` を含むセグメント（`a%2Fb`）が 2 段に化けて割り戻せない
                    // ——SharePoint 側と同じ欠陥がこちらにもあった（#1794）。
                    let normalized_encoded = normalize_url_segments(&path_segs)
                        .iter()
                        .map(|s| urlencoding::encode(s).into_owned())
                        .collect::<Vec<_>>()
                        .join("/");
                    if normalized_encoded.is_empty() {
                        Self::OneDrive {
                            url: format!("https://{}", host),
                        }
                    } else {
                        Self::OneDrive {
                            url: format!("https://{}/{}", host, normalized_encoded),
                        }
                    }
                } else {
                    self.clone()
                }
            }
            Self::Sftp {
                host,
                port,
                user,
                path,
            } => {
                // サーバー上の POSIX パスの `.` / `..` を解決し、先頭 `/` を復元する。
                let normalized = normalize_url_path(path);
                Self::Sftp {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("/{}", normalized),
                }
            }
            Self::Ftp {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // サーバー上の POSIX パスの `.` / `..` を解決し、先頭 `/` を復元する。
                let normalized = normalize_url_path(path);
                Self::Ftp {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("/{}", normalized),
                    secure: *secure,
                }
            }
            Self::WebDav {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // サーバー上の絶対パスの `.` / `..` を解決し、先頭 `/` を復元する。
                let normalized = normalize_url_path(path);
                Self::WebDav {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("/{}", normalized),
                    secure: *secure,
                }
            }
            Self::S3 {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // ナビゲーション（`..` で親フォルダーへ）のための正規化。**キーそのものの
                // 正規化ではない**点に注意 — S3 のキーは `..` を含みうるが、それは
                // `VirtualPath` としてユーザーが辿る対象ではないので、ここでは他の
                // 接続型 FS と同じ POSIX 解決でよい（署名側の `canonical_uri` は
                // 正規化しない、という S3 の要件とは層が違う）。
                let normalized = normalize_url_path(path);
                Self::S3 {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("/{}", normalized),
                    secure: *secure,
                }
            }
            Self::Seafile {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // ナビゲーション（`..` で親フォルダーへ）のための正規化。他の接続型 FS と同じ
                // POSIX 解決でよい。
                let normalized = normalize_url_path(path);
                Self::Seafile {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("/{}", normalized),
                    secure: *secure,
                }
            }
            Self::Mega { user, path } => Self::Mega {
                user: user.clone(),
                path: format!("/{}", normalize_url_path(path)),
            },
            Self::Wpd { device, path } => Self::Wpd {
                device: device.clone(),
                path: format!("/{}", normalize_url_path(path)),
            },
            Self::Search { base, query } => Self::Search {
                base: Box::new(base.normalize()),
                query: query.clone(),
            },
            // id は `.` / `..` を解決する対象を持たない不透明な文字列（#1317 の安定 ID）。
            Self::TagQuery { id } => Self::TagQuery { id: id.clone() },
        }
    }
}
