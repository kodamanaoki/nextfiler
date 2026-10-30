//! 接続型 FS（SFTP / FTP / WebDAV / S3 / Seafile / MEGA）の接続確立フロー。
//!
//! 「接続ダイアログを出す → TOFU を確認する → 資格情報を事前検証する → 永続化して FS を
//! 生成する」までを担い、**ナビゲーションはしない**。接続先は [`ConnectOutcome`] として返し、
//! どこを開くか（開くかどうか）は呼び出し側が決める。
//!
//! 呼び出し側は 2 つある（#1329）:
//!
//! - メニュー／コマンド（`sftp-connect` 等）→ 返った [`VirtualPath`] へ移動する
//! - 接続管理ダイアログの「新規」「編集」→ モーダルの中から呼ぶため `WindowState` を触れない
//!
//! そのため本モジュールは `WindowState` に依存せず、接続ホルダーと HWND / HFONT だけを取る。

use std::sync::Arc;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::cert_tofu::CertStatus;
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::json_file::StoreLoadProblem;
use crate::infrastructure::mega_filesystem::{LoginOutcome as MegaLoginOutcome, MegaConnections};
use crate::infrastructure::s3_filesystem::S3Connections;
use crate::infrastructure::seafile_filesystem::{LoginOutcome, SeafileConnections};
use crate::infrastructure::sftp_filesystem::{HostKeyStatus, SftpConnections};
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::ftp_connect_dialog::FtpConnectDialog;
use crate::presentation::dialogs::mega_connect_dialog::{MegaConnectDialog, MegaConnectResult};
use crate::presentation::dialogs::s3_connect_dialog::S3ConnectDialog;
use crate::presentation::dialogs::seafile_connect_dialog::{
    SeafileConnectDialog, SeafileConnectResult,
};
use crate::presentation::dialogs::sftp_connect_dialog::SftpConnectDialog;
use crate::presentation::dialogs::webdav_connect_dialog::WebDavConnectDialog;

/// 接続確立フローが扱うプロトコル。
///
/// スキーム文字列ではなく enum にするのは、`ftp` / `ftps` のように 1 つの接続ダイアログが
/// 2 スキームを受け持つため（TLS の有無はダイアログ内のチェックボックス）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionKind {
    Sftp,
    /// `ftp://` と `ftps://` の両方。
    Ftp,
    /// `webdav://` と `davs://` の両方。
    WebDav,
    /// `s3://` と `s3http://` の両方。
    S3,
    /// `seafile://` と `seafilehttp://` の両方。
    Seafile,
    /// `mega://`。
    Mega,
}

impl ConnectionKind {
    /// 保存済みプロファイルのスキームから、編集で開くべき接続ダイアログを決める。
    /// 接続型 FS 以外のスキーム（`smb` など）は `None`。
    pub fn from_scheme(scheme: &str) -> Option<Self> {
        match scheme.to_ascii_lowercase().as_str() {
            "sftp" => Some(Self::Sftp),
            "ftp" | "ftps" => Some(Self::Ftp),
            "webdav" | "davs" => Some(Self::WebDav),
            "s3" | "s3http" => Some(Self::S3),
            "seafile" | "seafilehttp" => Some(Self::Seafile),
            "mega" => Some(Self::Mega),
            _ => None,
        }
    }
}

/// 接続確立の結果。
pub struct ConnectOutcome {
    /// 接続先のルート（呼び出し側がここへ移動する）。
    pub vpath: VirtualPath,
    /// 実際に永続化されたエンドポイントプロファイル。
    ///
    /// 編集で接続先そのものが変わったかの判定
    /// （[`ConnectionManagerService::forget_replaced`](crate::application::connection_manager_service::ConnectionManagerService::forget_replaced)）
    /// に使う。identity の規則は各ホルダーの `endpoint_profile` が単一ソース。
    pub profile: ConnectionProfile,
}

/// 表示中のパスが指す接続のエンドポイントプロファイルを返す。接続型 FS 以外は `None`。
///
/// 「このペインは削除された接続の上にいるか」を判定するために使う（#1329）。identity の
/// 組み立ては各ホルダーの `endpoint_profile` に委ね、ここでは**規則を書き写さない**
/// （書き写すと S3 のようにアクセスキー ID まで含む identity でずれる）。
pub fn endpoint_profile_of(vpath: &VirtualPath) -> Option<ConnectionProfile> {
    match vpath {
        VirtualPath::Sftp {
            host, port, user, ..
        } => Some(crate::infrastructure::sftp_filesystem::endpoint_profile(
            host, *port, user,
        )),
        VirtualPath::Ftp {
            host,
            port,
            user,
            secure,
            ..
        } => Some(crate::infrastructure::ftp_filesystem::endpoint_profile(
            host, *port, user, *secure,
        )),
        VirtualPath::WebDav {
            host,
            port,
            user,
            secure,
            ..
        } => Some(crate::infrastructure::webdav_filesystem::endpoint_profile(
            host, *port, user, *secure,
        )),
        VirtualPath::S3 {
            host,
            port,
            user,
            secure,
            ..
        } => Some(crate::infrastructure::s3_filesystem::endpoint_profile(
            host, *port, user, *secure,
        )),
        VirtualPath::Seafile {
            host,
            port,
            user,
            secure,
            ..
        } => Some(crate::infrastructure::seafile_filesystem::endpoint_profile(
            host, *port, user, *secure,
        )),
        VirtualPath::Mega { user, .. } => Some(
            crate::infrastructure::mega_filesystem::endpoint_profile(user),
        ),
        _ => None,
    }
}

/// 全プロトコルの接続ホルダー束。接続管理ダイアログが `Rc` の状態として保持できるよう
/// `Arc` を持ち、`clone` は参照カウントの増加だけで済む。
#[derive(Clone)]
pub struct ConnectionHolders {
    pub sftp: Arc<SftpConnections>,
    pub ftp: Arc<FtpConnections>,
    pub webdav: Arc<WebDavConnections>,
    pub s3: Arc<S3Connections>,
    pub seafile: Arc<SeafileConnections>,
    pub mega: Arc<MegaConnections>,
}

/// 保存済みプロファイルから接続ダイアログの初期値を取り出す。
///
/// **プロファイルに保存されている項目しか埋められない。** 接続の identity に含めない値
/// （WebDAV の開始パス、S3 の開始バケット）はそもそも保存されていないので、編集でも空のまま
/// 各ダイアログの既定値になる。
struct Prefill<'a> {
    host: Option<&'a str>,
    port: Option<u16>,
    user: Option<&'a str>,
    /// TLS を使うスキーム（`ftps` / `davs` / `s3`）なら `Some(true)`。
    secure: Option<bool>,
}

impl<'a> Prefill<'a> {
    fn none() -> Self {
        Self {
            host: None,
            port: None,
            user: None,
            secure: None,
        }
    }

    fn from_profile(profile: &'a ConnectionProfile) -> Self {
        let scheme = profile.scheme.to_ascii_lowercase();
        Self {
            host: Some(profile.host.as_str()),
            port: profile.port,
            user: profile.username.as_deref(),
            secure: Some(matches!(
                scheme.as_str(),
                "ftps" | "davs" | "s3" | "seafile"
            )),
        }
    }
}

pub struct ConnectFlow;

impl ConnectFlow {
    /// プロトコルを指定して接続フローを実行する。
    ///
    /// `previous` を渡すと編集（保存済みの値を初期値に入れる）、`None` なら新規接続。
    /// 取り消し・失敗時は `None`（失敗はフローの中でメッセージボックスに出す）。
    pub fn connect(
        parent: HWND,
        h_font: HFONT,
        holders: &ConnectionHolders,
        kind: ConnectionKind,
        previous: Option<&ConnectionProfile>,
    ) -> Option<ConnectOutcome> {
        let prefill = match previous {
            Some(profile) => Prefill::from_profile(profile),
            None => Prefill::none(),
        };
        match kind {
            ConnectionKind::Sftp => Self::connect_sftp(
                parent,
                h_font,
                &holders.sftp,
                prefill.host,
                prefill.port,
                prefill.user,
            ),
            ConnectionKind::Ftp => Self::connect_ftp(
                parent,
                h_font,
                &holders.ftp,
                prefill.host,
                prefill.port,
                prefill.user,
                prefill.secure,
            ),
            ConnectionKind::WebDav => Self::connect_webdav(
                parent,
                h_font,
                &holders.webdav,
                prefill.host,
                prefill.port,
                None,
                prefill.user,
                prefill.secure,
            ),
            ConnectionKind::S3 => Self::connect_s3(
                parent,
                h_font,
                &holders.s3,
                prefill.host,
                prefill.port,
                None,
                prefill.user,
                prefill.secure,
            ),
            ConnectionKind::Seafile => Self::connect_seafile(
                parent,
                h_font,
                &holders.seafile,
                prefill.host,
                prefill.port,
                prefill.user,
                prefill.secure,
            ),
            ConnectionKind::Mega => Self::connect_mega(parent, h_font, &holders.mega, prefill.user),
        }
    }

    /// SFTP: 接続ダイアログ → ホスト鍵 TOFU → 資格情報の事前検証 → 永続化＋FS 生成。
    pub fn connect_sftp(
        parent: HWND,
        h_font: HFONT,
        connections: &SftpConnections,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_user: Option<&str>,
    ) -> Option<ConnectOutcome> {
        let result =
            SftpConnectDialog::show(parent, h_font, initial_host, initial_port, initial_user)?;

        let show_error = |e: &AppError| {
            DialogHelper::show_error_message(
                parent,
                &crate::fl!("sftp-connect-error-title"),
                &crate::fl!(
                    "sftp-connect-error-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(e)
                ),
            );
        };

        // ホスト鍵 TOFU: 認証前に鍵を取得し、未知／不一致なら受理を確認する。
        match connections.probe_host_key(&result.host, result.port) {
            Ok(captured) => {
                let accept = match &captured.status {
                    HostKeyStatus::Match => true,
                    HostKeyStatus::New => DialogHelper::confirm_yes_no(
                        parent,
                        &crate::fl!("sftp-tofu-title"),
                        &with_trust_store_notice(
                            crate::fl!(
                                "sftp-tofu-unknown-host",
                                host = result.host.clone(),
                                fingerprint = captured.fingerprint.clone()
                            ),
                            connections.known_hosts().load_problem().as_ref(),
                        ),
                    ),
                    HostKeyStatus::Mismatch { stored } => DialogHelper::confirm_yes_no(
                        parent,
                        &crate::fl!("sftp-tofu-title"),
                        &crate::fl!(
                            "sftp-tofu-mismatch",
                            host = result.host.clone(),
                            stored = stored.clone(),
                            fingerprint = captured.fingerprint.clone()
                        ),
                    ),
                };
                if !accept {
                    return None;
                }
                if !matches!(captured.status, HostKeyStatus::Match)
                    && let Err(e) =
                        connections.trust_host_key(&result.host, result.port, &captured.fingerprint)
                {
                    log::error!("Failed to record SFTP host key: {}", e);
                    // 保存できなくても、このセッションだけは信頼して接続を続ける（#2876）。
                    // 通知のモーダルより先に信頼しておく（その間の再接続を Strict で落とさない）。
                    connections.known_hosts().trust_for_session(
                        &result.host,
                        result.port,
                        &captured.fingerprint,
                    );
                    notify_trust_not_saved(
                        parent,
                        &crate::fl!("sftp-tofu-title"),
                        TrustTarget::HostKey,
                        &e,
                        connections.known_hosts().load_problem().as_ref(),
                    );
                }
            }
            Err(e) => {
                show_error(&e);
                return None;
            }
        }

        // 資格情報を事前検証する（実際に接続・認証まで通す）。誤った資格情報のまま register すると、
        // 遅延接続の FS が背景の初回列挙で初めて失敗し、そのとき既に DPAPI 保存・キャッシュ済みに
        // なりうる。ここで先に確かめ、失敗ならエラー提示して保存・キャッシュを回避する。
        if let Err(e) =
            connections.probe_auth(&result.host, result.port, &result.user, &result.credential)
        {
            show_error(&e);
            return None;
        }

        // 資格情報を永続化し FS を生成・キャッシュする（実接続は初回列挙時に遅延実行）。
        if let Err(e) = connections.register(
            &result.host,
            result.port,
            &result.user,
            result.credential,
            result.save_credentials,
        ) {
            show_error(&e);
            return None;
        }

        Some(ConnectOutcome {
            profile: crate::infrastructure::sftp_filesystem::endpoint_profile(
                &result.host,
                result.port,
                &result.user,
            ),
            vpath: VirtualPath::Sftp {
                host: result.host,
                port: result.port,
                user: result.user,
                path: "/".to_string(),
            },
        })
    }

    /// FTP / FTPS: 接続ダイアログ →（FTPS なら証明書 TOFU）→ 資格情報の事前検証
    /// → 永続化＋FS 生成。
    pub fn connect_ftp(
        parent: HWND,
        h_font: HFONT,
        connections: &FtpConnections,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_user: Option<&str>,
        initial_secure: Option<bool>,
    ) -> Option<ConnectOutcome> {
        let result = FtpConnectDialog::show(
            parent,
            h_font,
            initial_host,
            initial_port,
            initial_user,
            initial_secure,
        )?;

        let show_error = |e: &AppError| {
            DialogHelper::show_error_message(
                parent,
                &crate::fl!("ftp-connect-error-title"),
                &crate::fl!(
                    "ftp-connect-error-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(e)
                ),
            );
        };

        // FTPS のみ証明書 TOFU: 認証前に証明書を取得し、未知／不一致なら受理を確認する。
        if result.secure {
            match connections.probe_cert(&result.host, result.port) {
                Ok(captured) => {
                    let accept = match &captured.status {
                        CertStatus::Match => true,
                        CertStatus::New => DialogHelper::confirm_yes_no(
                            parent,
                            &crate::fl!("ftp-tofu-title"),
                            &with_trust_store_notice(
                                crate::fl!(
                                    "ftp-tofu-unknown-cert",
                                    host = result.host.clone(),
                                    fingerprint = captured.fingerprint.clone()
                                ),
                                connections.trusted_certs().load_problem().as_ref(),
                            ),
                        ),
                        CertStatus::Mismatch { stored } => DialogHelper::confirm_yes_no(
                            parent,
                            &crate::fl!("ftp-tofu-title"),
                            &crate::fl!(
                                "ftp-tofu-mismatch",
                                host = result.host.clone(),
                                stored = stored.clone(),
                                fingerprint = captured.fingerprint.clone()
                            ),
                        ),
                    };
                    if !accept {
                        return None;
                    }
                    if !matches!(captured.status, CertStatus::Match)
                        && let Err(e) =
                            connections.trust_cert(&result.host, result.port, &captured.fingerprint)
                    {
                        log::error!("Failed to record FTPS certificate: {}", e);
                        // 保存できなくても、このセッションだけは信頼して接続を続ける（#2876）。
                        // 通知のモーダルより先に信頼しておく（その間の再接続を Strict で落とさない）。
                        connections.trusted_certs().trust_for_session(
                            &result.host,
                            result.port,
                            &captured.fingerprint,
                        );
                        notify_trust_not_saved(
                            parent,
                            &crate::fl!("ftp-tofu-title"),
                            TrustTarget::Certificate,
                            &e,
                            connections.trusted_certs().load_problem().as_ref(),
                        );
                    }
                }
                Err(e) => {
                    show_error(&e);
                    return None;
                }
            }
        }

        // 資格情報を事前検証する（SFTP と同じ判断。誤資格情報の保存・キャッシュを避ける）。
        if let Err(e) = connections.probe_auth(
            &result.host,
            result.port,
            &result.user,
            result.secure,
            &result.credential,
        ) {
            show_error(&e);
            return None;
        }

        if let Err(e) = connections.register(
            &result.host,
            result.port,
            &result.user,
            result.secure,
            result.credential,
            result.save_credentials,
        ) {
            show_error(&e);
            return None;
        }

        Some(ConnectOutcome {
            profile: crate::infrastructure::ftp_filesystem::endpoint_profile(
                &result.host,
                result.port,
                &result.user,
                result.secure,
            ),
            vpath: VirtualPath::Ftp {
                host: result.host,
                port: result.port,
                user: result.user,
                path: "/".to_string(),
                secure: result.secure,
            },
        })
    }

    /// WebDAV: 接続ダイアログ →（HTTPS なら証明書 TOFU）→ 資格情報と開始パスの事前検証
    /// → 永続化＋FS 生成。
    #[allow(clippy::too_many_arguments)]
    pub fn connect_webdav(
        parent: HWND,
        h_font: HFONT,
        connections: &WebDavConnections,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_path: Option<&str>,
        initial_user: Option<&str>,
        initial_secure: Option<bool>,
    ) -> Option<ConnectOutcome> {
        let result = WebDavConnectDialog::show(
            parent,
            h_font,
            initial_host,
            initial_port,
            initial_path,
            initial_user,
            initial_secure,
        )?;

        let show_error = |e: &AppError| {
            DialogHelper::show_error_message(
                parent,
                &crate::fl!("webdav-connect-error-title"),
                &crate::fl!(
                    "webdav-connect-error-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(e)
                ),
            );
        };

        // HTTPS のみ証明書 TOFU: 認証前に証明書を取得し、未知／不一致なら受理を確認する。
        if result.secure {
            match connections.probe_cert(&result.host, result.port) {
                Ok(captured) => {
                    let accept = match &captured.status {
                        CertStatus::Match => true,
                        CertStatus::New => DialogHelper::confirm_yes_no(
                            parent,
                            &crate::fl!("webdav-tofu-title"),
                            &with_trust_store_notice(
                                crate::fl!(
                                    "webdav-tofu-unknown-cert",
                                    host = result.host.clone(),
                                    fingerprint = captured.fingerprint.clone()
                                ),
                                connections.trusted_certs().load_problem().as_ref(),
                            ),
                        ),
                        CertStatus::Mismatch { stored } => DialogHelper::confirm_yes_no(
                            parent,
                            &crate::fl!("webdav-tofu-title"),
                            &crate::fl!(
                                "webdav-tofu-mismatch",
                                host = result.host.clone(),
                                stored = stored.clone(),
                                fingerprint = captured.fingerprint.clone()
                            ),
                        ),
                    };
                    if !accept {
                        return None;
                    }
                    if !matches!(captured.status, CertStatus::Match)
                        && let Err(e) =
                            connections.trust_cert(&result.host, result.port, &captured.fingerprint)
                    {
                        log::error!("Failed to record WebDAV certificate: {}", e);
                        // 保存できなくても、このセッションだけは信頼して接続を続ける（#2876）。
                        // 通知のモーダルより先に信頼しておく（その間の再接続を Strict で落とさない）。
                        connections.trusted_certs().trust_for_session(
                            &result.host,
                            result.port,
                            &captured.fingerprint,
                        );
                        notify_trust_not_saved(
                            parent,
                            &crate::fl!("webdav-tofu-title"),
                            TrustTarget::Certificate,
                            &e,
                            connections.trusted_certs().load_problem().as_ref(),
                        );
                    }
                }
                Err(e) => {
                    show_error(&e);
                    return None;
                }
            }
        }

        // 資格情報と開始パスを事前検証する（実際に PROPFIND まで通す）。
        if let Err(e) = connections.probe_auth(
            &result.host,
            result.port,
            result.secure,
            &result.path,
            result.credential.as_ref(),
        ) {
            show_error(&e);
            return None;
        }

        if let Err(e) = connections.register(
            &result.host,
            result.port,
            &result.user,
            result.secure,
            result.credential,
            result.save_credentials,
        ) {
            show_error(&e);
            return None;
        }

        Some(ConnectOutcome {
            profile: crate::infrastructure::webdav_filesystem::endpoint_profile(
                &result.host,
                result.port,
                &result.user,
                result.secure,
            ),
            vpath: VirtualPath::WebDav {
                host: result.host,
                port: result.port,
                user: result.user,
                path: result.path,
                secure: result.secure,
            },
        })
    }

    /// S3 / S3 互換: 接続ダイアログ → 資格情報の事前検証 → 永続化＋FS 生成。
    ///
    /// WebDAV との違いは 2 点:
    ///
    /// - **証明書 TOFU が無い。** 対象が公的 CA の証明書を持つサービス（AWS / Wasabi / R2）
    ///   なので通常の検証に委ね、自己署名の開発サーバーは平文 `s3http://` を使う。
    /// - **アクセスキー ID を [`VirtualPath`] に載せる。** 同じエンドポイントを複数アカウントで
    ///   使い分けられるようにするため（接続の identity の一部）。
    #[allow(clippy::too_many_arguments)]
    pub fn connect_s3(
        parent: HWND,
        h_font: HFONT,
        connections: &S3Connections,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_path: Option<&str>,
        initial_access_key_id: Option<&str>,
        initial_secure: Option<bool>,
    ) -> Option<ConnectOutcome> {
        let result = S3ConnectDialog::show(
            parent,
            h_font,
            initial_host,
            initial_port,
            initial_path,
            initial_access_key_id,
            initial_secure,
        )?;

        let show_error = |e: &AppError| {
            DialogHelper::show_error_message(
                parent,
                &crate::fl!("s3-connect-error-title"),
                &crate::fl!(
                    "s3-connect-error-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(e)
                ),
            );
        };

        // 開始パスにバケットが含まれるならそれを渡す。**`ListBuckets` に固定すると
        // `s3:ListAllMyBuckets` を持たない最小権限キー（特定バケットだけに権限を与えた
        // 通常の構成）が登録すらできない** — あれは別のアクションだから。
        let probe_bucket = probe_bucket_from_path(&result.path);
        if let Err(e) = connections.probe_auth(
            &result.host,
            result.port,
            result.secure,
            probe_bucket.as_deref(),
            &result.credential,
        ) {
            show_error(&e);
            return None;
        }

        // S3 は identity にアクセスキー ID を含む。`register` は**資格情報から**それを取るので、
        // 戻り値のプロファイルも同じ導出にする（ダイアログの `access_key_id` フィールドから
        // 作ると、両者がずれたときに編集の後始末が別の接続を消しにいく）。
        let access_key_id = result.credential.username().unwrap_or_default().to_string();

        if let Err(e) = connections.register(
            &result.host,
            result.port,
            result.secure,
            result.credential,
            result.save_credentials,
        ) {
            show_error(&e);
            return None;
        }

        Some(ConnectOutcome {
            profile: crate::infrastructure::s3_filesystem::endpoint_profile(
                &result.host,
                result.port,
                &access_key_id,
                result.secure,
            ),
            vpath: VirtualPath::S3 {
                host: result.host,
                port: result.port,
                user: result.access_key_id,
                path: result.path,
                secure: result.secure,
            },
        })
    }

    /// Seafile: 接続ダイアログ → パスワードを API トークンへ引き換え → 永続化＋FS 生成。
    ///
    /// S3 との違い:
    ///
    /// - **保存するのはトークンだけ。** パスワードは `login` に渡すだけで、`register` にも
    ///   どこにも渡さない（2 段階認証ではパスワードを再利用できず、トークンで足りるため）。
    /// - **ログインの拒否・2 段階認証コードの要求ではダイアログを開き直す。** 入力値（ホスト・
    ///   ポート・ユーザー・HTTPS）は保つ。コード要求のときは**パスワードも戻して**コード欄から
    ///   続けられるようにする。拒否のときはパスワードを空に戻す。キャンセルで抜ける。
    ///   それ以外の失敗（接続不能など）はメッセージを出して `None`（S3 と同じ）。
    /// - ログインが成功した時点でトークンの有効性は確かめられているので、`probe_auth` は呼ばない。
    pub fn connect_seafile(
        parent: HWND,
        h_font: HFONT,
        connections: &SeafileConnections,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_user: Option<&str>,
        initial_secure: Option<bool>,
    ) -> Option<ConnectOutcome> {
        let show_error = |e: &AppError| {
            DialogHelper::show_error_message(
                parent,
                &crate::fl!("seafile-connect-error-title"),
                &crate::fl!(
                    "seafile-connect-error-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(e)
                ),
            );
        };

        // 開き直しのたびに更新する入力値。
        let mut inputs = SeafileReopenInputs {
            host: initial_host.map(str::to_string),
            port: initial_port,
            user: initial_user.map(str::to_string),
            secure: initial_secure,
            password: None,
            save: true,
        };

        let (result, token) = loop {
            let result = SeafileConnectDialog::show(
                parent,
                h_font,
                inputs.host.as_deref(),
                inputs.port,
                inputs.user.as_deref(),
                inputs.secure,
                inputs.password.as_deref(),
                inputs.save,
            )?;
            inputs.carry_over(&result);

            match connections.login(
                &result.host,
                result.port,
                result.secure,
                &result.user,
                &result.password,
                result.otp.as_deref(),
            ) {
                Ok(LoginOutcome::Token(token)) => break (result, token),
                Ok(LoginOutcome::OtpRequired) => {
                    DialogHelper::show_error_message(
                        parent,
                        &crate::fl!("seafile-connect-error-title"),
                        &crate::fl!("seafile-connect-error-otp-required"),
                    );
                    inputs.password = Some(result.password);
                }
                Err(e @ AppError::AuthenticationError(_)) => show_error(&e),
                Err(e) => {
                    show_error(&e);
                    return None;
                }
            }
        };

        // 識別子は `endpoint_profile` が単一ソース。パスワードはここから先へ持ち込まない。
        let profile = crate::infrastructure::seafile_filesystem::endpoint_profile(
            &result.host,
            result.port,
            &result.user,
            result.secure,
        );
        if let Err(e) = connections.register(
            &profile,
            Credential::ApiToken {
                username: result.user.clone(),
                token,
            },
            result.save_credentials,
        ) {
            show_error(&e);
            return None;
        }

        Some(ConnectOutcome {
            profile,
            vpath: VirtualPath::Seafile {
                host: result.host,
                port: result.port,
                user: result.user,
                path: "/".to_string(),
                secure: result.secure,
            },
        })
    }

    /// MEGA: 接続ダイアログ → パスワードをセッションへ引き換え → 永続化＋FS 生成。
    ///
    /// Seafile と同じ形（パスワードは `login` に渡すだけで保存しない・拒否と 2 段階認証コードの
    /// 要求ではダイアログを開き直す・それ以外の失敗はメッセージを出して `None`）。接続先は
    /// `mega.nz` 固定なのでサーバーの入力は無く、開く場所は常に Cloud Drive のルート（`/`）。
    pub fn connect_mega(
        parent: HWND,
        h_font: HFONT,
        connections: &MegaConnections,
        initial_user: Option<&str>,
    ) -> Option<ConnectOutcome> {
        let show_error = |e: &AppError| {
            DialogHelper::show_error_message(
                parent,
                &crate::fl!("mega-connect-error-title"),
                &crate::fl!(
                    "mega-connect-error-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(e)
                ),
            );
        };

        let mut inputs = MegaReopenInputs {
            user: initial_user.map(str::to_string),
            password: None,
            save: true,
        };

        let (result, credential) = loop {
            let result = MegaConnectDialog::show(
                parent,
                h_font,
                inputs.user.as_deref(),
                inputs.password.as_deref(),
                inputs.save,
            )?;
            inputs.carry_over(&result);

            match connections.login(&result.user, &result.password, result.otp.as_deref()) {
                Ok(MegaLoginOutcome::LoggedIn(credential)) => break (result, credential),
                Ok(MegaLoginOutcome::MfaRequired) => {
                    DialogHelper::show_error_message(
                        parent,
                        &crate::fl!("mega-connect-error-title"),
                        &crate::fl!("mega-connect-error-otp-required"),
                    );
                    inputs.password = Some(result.password);
                }
                // `MegaConnections::login` が `AuthenticationError` を返すのはサーバーがログインを
                // 拒否したときだけ。中身は英語の固定文なので、翻訳した文言で知らせる（実機検証で
                // 日本語の画面に英文がそのまま出ていた）。
                Err(AppError::AuthenticationError(_)) => {
                    DialogHelper::show_error_message(
                        parent,
                        &crate::fl!("mega-connect-error-title"),
                        &crate::fl!("mega-connect-error-rejected"),
                    );
                }
                Err(e) => {
                    show_error(&e);
                    return None;
                }
            }
        };

        // 識別子は `endpoint_profile` が単一ソース。パスワードはここから先へ持ち込まない。
        let profile = crate::infrastructure::mega_filesystem::endpoint_profile(&result.user);
        if let Err(e) = connections.register(&profile, credential, result.save_credentials) {
            show_error(&e);
            return None;
        }
        let user = profile.username.clone().unwrap_or_default();
        Some(ConnectOutcome {
            profile,
            vpath: VirtualPath::Mega {
                user,
                path: "/".to_string(),
            },
        })
    }
}

/// MEGA 接続ダイアログを開き直すときに引き継ぐ入力値（[`SeafileReopenInputs`] と同じ規則）。
struct MegaReopenInputs {
    user: Option<String>,
    /// 2 段階認証コードの要求後だけ `Some`（呼び出し側が代入する）。
    password: Option<String>,
    /// 「資格情報を保存する」。前回の選択を保つ。
    save: bool,
}

impl MegaReopenInputs {
    /// ダイアログの結果を次の表示へ引き継ぐ。パスワードは既定で空へ戻す。
    fn carry_over(&mut self, result: &MegaConnectResult) {
        self.user = Some(result.user.clone());
        self.save = result.save_credentials;
        self.password = None;
    }
}

/// Seafile 接続ダイアログを開き直すときに引き継ぐ入力値。
struct SeafileReopenInputs {
    host: Option<String>,
    port: Option<u16>,
    user: Option<String>,
    secure: Option<bool>,
    /// 2 段階認証コードの要求後だけ `Some`（呼び出し側が代入する）。
    password: Option<String>,
    /// 「資格情報を保存する」。前回の選択を保つ（既定の「オン」へ戻すと、外した利用者の意思が
    /// 開き直しのたびに無視される）。
    save: bool,
}

impl SeafileReopenInputs {
    /// ダイアログの結果を次の表示へ引き継ぐ。パスワードは既定で空へ戻す。
    fn carry_over(&mut self, result: &SeafileConnectResult) {
        self.host = Some(result.host.clone());
        self.port = Some(result.port);
        self.user = Some(result.user.clone());
        self.secure = Some(result.secure);
        self.save = result.save_credentials;
        self.password = None;
    }
}

/// S3 接続ダイアログの開始パス（`/バケット/キー`）から、資格情報の検証に使うバケット名を
/// 取り出す（#407）。ルート（`/`）を指定した場合は `None`。
///
/// バケットが分かるなら `ListBuckets`（別アクション `s3:ListAllMyBuckets` が要る）ではなく
/// **そのバケットの列挙**で検証する。特定バケットにだけ権限を与えた最小権限キーを
/// 「資格情報が不正」として弾かないため。
fn probe_bucket_from_path(path: &str) -> Option<String> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.split('/').next().unwrap_or(trimmed).to_string())
}

/// 「未登録のホスト鍵／証明書」の確認文に、信頼記録を読めなかったことの注意を付け足す（#2875）。
///
/// 記録が読めないと全サーバーが `New` になり、鍵の変更（`Mismatch` の警告）が初回接続の確認に
/// 化ける。利用者がそれを知らないまま受理すると TOFU の意味が無くなるので、受理を問うこの場で
/// 伝える。問題が無ければ元の文のまま返す。
fn with_trust_store_notice(message: String, problem: Option<&StoreLoadProblem>) -> String {
    let notice = match problem {
        None => return message,
        Some(StoreLoadProblem::Preserved(backup)) => crate::fl!(
            "tofu-trust-store-preserved",
            path = backup.display().to_string()
        ),
        Some(StoreLoadProblem::NotWritable) => crate::fl!("tofu-trust-store-not-writable"),
    };
    format!("{message}\n\n{notice}")
}

/// 保存できなかった信頼記録の種類（通知の文言を選ぶ）。
enum TrustTarget {
    HostKey,
    Certificate,
}

/// TOFU 受理後の記録が書けなかったことと、このセッションだけの信頼になることの文面（#2876）。
fn trust_not_saved_message(target: TrustTarget, e: &AppError) -> String {
    let message = crate::presentation::error_notification::ErrorPresenter::localize(e);
    match target {
        TrustTarget::HostKey => crate::fl!("tofu-host-key-not-saved", message = message),
        TrustTarget::Certificate => crate::fl!("tofu-cert-not-saved", message = message),
    }
}

/// 記録の保存失敗を利用者へ伝える。モーダルの間は何も保持しない。
///
/// 信頼記録を読めず書き込みを拒否している（`NotWritable`）ときは、確認ダイアログの注意文
/// （[`with_trust_store_notice`]）で「保存されない」と予告済みなので重ねて出さない。
fn notify_trust_not_saved(
    parent: HWND,
    title: &str,
    target: TrustTarget,
    e: &AppError,
    problem: Option<&StoreLoadProblem>,
) {
    if !should_notify_trust_not_saved(problem) {
        return;
    }
    DialogHelper::show_error_message(parent, title, &trust_not_saved_message(target, e));
}

/// 保存失敗を通知するか。`NotWritable` は確認ダイアログで予告済みなので通知しない。
fn should_notify_trust_not_saved(problem: Option<&StoreLoadProblem>) -> bool {
    !matches!(problem, Some(StoreLoadProblem::NotWritable))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 書き込み拒否（NotWritable）は確認ダイアログで予告済みなので、保存失敗の通知を重ねない（#2876）。
    #[test]
    fn trust_not_saved_is_not_notified_again_when_store_is_not_writable() {
        assert!(should_notify_trust_not_saved(None));
        let backup = std::path::PathBuf::from(r"C:\data\known_hosts.json.invalid");
        assert!(should_notify_trust_not_saved(Some(
            &StoreLoadProblem::Preserved(backup)
        )));
        assert!(!should_notify_trust_not_saved(Some(
            &StoreLoadProblem::NotWritable
        )));
    }

    /// 保存失敗の通知に原因が差し込まれ、ホスト鍵と証明書で別の文言になる（#2876）。
    #[test]
    fn trust_not_saved_message_embeds_cause_per_target() {
        crate::tests::i18n::init_i18n();
        let e = AppError::Io(std::io::Error::other("disk full"));
        let host = trust_not_saved_message(TrustTarget::HostKey, &e);
        let cert = trust_not_saved_message(TrustTarget::Certificate, &e);
        assert!(host.contains("disk full"), "{host}");
        assert!(cert.contains("disk full"), "{cert}");
        assert_ne!(host, cert);
        // 空行を挟んだ 2 段落目（このセッションだけ信頼する旨）まで届いている。
        assert!(host.contains("disk full\n\n"), "{host:?}");
        assert!(cert.contains("disk full\n\n"), "{cert:?}");
    }

    /// 信頼記録に問題が無ければ確認文は変わらず、退避済みなら注意と保存先が付く（#2875）。
    #[test]
    fn trust_store_notice_is_appended_only_when_records_were_unreadable() {
        // 保存先が文面へ差し込まれることまで見るため、実カタログを読み込む。
        crate::tests::i18n::init_i18n();
        assert_eq!(with_trust_store_notice("base".to_string(), None), "base");

        let backup = std::path::PathBuf::from(r"C:\data\known_hosts.json.invalid");
        let preserved = with_trust_store_notice(
            "base".to_string(),
            Some(&StoreLoadProblem::Preserved(backup.clone())),
        );
        assert!(preserved.starts_with("base\n\n"));
        assert!(preserved.contains(&backup.display().to_string()));
        assert!(preserved.ends_with(&crate::fl!(
            "tofu-trust-store-preserved",
            path = backup.display().to_string()
        )));

        let blocked =
            with_trust_store_notice("base".to_string(), Some(&StoreLoadProblem::NotWritable));
        assert!(blocked.starts_with("base\n\n"));
        assert_ne!(blocked, preserved);
    }

    /// 開き直しで「資格情報を保存する」を外した選択が保たれ、パスワードは空へ戻る。
    #[test]
    fn test_seafile_reopen_keeps_save_choice_and_clears_password() {
        let mut inputs = SeafileReopenInputs {
            host: None,
            port: None,
            user: None,
            secure: None,
            password: Some("old".to_string()),
            save: true,
        };
        let result = SeafileConnectResult {
            host: "h.example.com".to_string(),
            port: 8000,
            user: "a@example.com".to_string(),
            password: "pw".to_string(),
            otp: None,
            secure: false,
            save_credentials: false,
        };
        inputs.carry_over(&result);
        assert!(!inputs.save, "外した保存チェックが既定のオンへ戻らない");
        assert_eq!(inputs.password, None);
        assert_eq!(inputs.host.as_deref(), Some("h.example.com"));
        assert_eq!(inputs.port, Some(8000));
        assert_eq!(inputs.user.as_deref(), Some("a@example.com"));
        assert_eq!(inputs.secure, Some(false));
    }

    /// MEGA も同じ規則（#2536）: 外した保存チェックを保ち、パスワードは空へ戻す。
    #[test]
    fn test_mega_reopen_keeps_save_choice_and_clears_password() {
        let mut inputs = MegaReopenInputs {
            user: None,
            password: Some("old".to_string()),
            save: true,
        };
        inputs.carry_over(&MegaConnectResult {
            user: "a@example.com".to_string(),
            password: "pw".to_string(),
            otp: Some("123456".to_string()),
            save_credentials: false,
        });
        assert!(!inputs.save, "外した保存チェックが既定のオンへ戻らない");
        assert_eq!(inputs.password, None);
        assert_eq!(inputs.user.as_deref(), Some("a@example.com"));
    }

    /// 保存済みの MEGA プロファイルは MEGA の接続ダイアログで編集する。表示中の `mega://` から
    /// 引くプロファイルは `endpoint_profile` と同じ identity になる。
    #[test]
    fn test_mega_kind_and_endpoint_profile() {
        assert_eq!(
            ConnectionKind::from_scheme("mega"),
            Some(ConnectionKind::Mega)
        );
        let vpath = VirtualPath::from_string("mega://Alice@Example.com/AbCd1234");
        assert_eq!(
            endpoint_profile_of(&vpath),
            Some(crate::infrastructure::mega_filesystem::endpoint_profile(
                "alice@example.com"
            ))
        );
    }

    fn profile(scheme: &str, host: &str, port: u16, user: Option<&str>) -> ConnectionProfile {
        ConnectionProfile {
            scheme: scheme.to_string(),
            host: host.to_string(),
            port: Some(port),
            path: None,
            username: user.map(|u| u.to_string()),
            domain: None,
            display_name: None,
            credential_kind: None,
        }
    }

    #[test]
    fn test_kind_from_scheme_covers_every_connection_scheme() {
        // 1 つの接続ダイアログが 2 スキームを受け持つ組は同じ種別へ落ちる。
        assert_eq!(
            ConnectionKind::from_scheme("sftp"),
            Some(ConnectionKind::Sftp)
        );
        assert_eq!(
            ConnectionKind::from_scheme("ftp"),
            Some(ConnectionKind::Ftp)
        );
        assert_eq!(
            ConnectionKind::from_scheme("ftps"),
            Some(ConnectionKind::Ftp)
        );
        assert_eq!(
            ConnectionKind::from_scheme("webdav"),
            Some(ConnectionKind::WebDav)
        );
        assert_eq!(
            ConnectionKind::from_scheme("davs"),
            Some(ConnectionKind::WebDav)
        );
        assert_eq!(ConnectionKind::from_scheme("s3"), Some(ConnectionKind::S3));
        assert_eq!(
            ConnectionKind::from_scheme("seafile"),
            Some(ConnectionKind::Seafile)
        );
        assert_eq!(
            ConnectionKind::from_scheme("seafilehttp"),
            Some(ConnectionKind::Seafile)
        );
        assert_eq!(
            ConnectionKind::from_scheme("s3http"),
            Some(ConnectionKind::S3)
        );
        // 大小は問わない。
        assert_eq!(
            ConnectionKind::from_scheme("SFTP"),
            Some(ConnectionKind::Sftp)
        );
        // 接続管理ダイアログの対象外（SMB は専用ダイアログ、クラウドは登録フォルダー）。
        assert_eq!(ConnectionKind::from_scheme("smb"), None);
        assert_eq!(ConnectionKind::from_scheme("file"), None);
    }

    #[test]
    fn test_endpoint_profile_of_matches_the_holder_identity() {
        // 表示中のパスから作る identity が、接続を登録したときのものと一致すること。
        // ずれると「削除した接続の上にいるペイン」を見つけられない（または別のペインを巻き込む）。
        let sftp = endpoint_profile_of(&VirtualPath::Sftp {
            host: "h".into(),
            port: 2222,
            user: "alice".into(),
            path: "/srv".into(),
        })
        .unwrap();
        assert!(
            sftp.same_endpoint(&crate::infrastructure::sftp_filesystem::endpoint_profile(
                "h", 2222, "bob"
            ))
        );

        // S3 は identity にアクセスキー ID を含むので、別アカウントは別エンドポイント。
        let s3 = endpoint_profile_of(&VirtualPath::S3 {
            host: "h".into(),
            port: 443,
            user: "AKIA1".into(),
            path: "/bucket".into(),
            secure: true,
        })
        .unwrap();
        assert!(
            s3.same_endpoint(&crate::infrastructure::s3_filesystem::endpoint_profile(
                "h", 443, "AKIA1", true
            ))
        );
        assert!(
            !s3.same_endpoint(&crate::infrastructure::s3_filesystem::endpoint_profile(
                "h", 443, "AKIA2", true
            ))
        );

        // Seafile は identity にログイン名を含む。別アカウント・別スキームは別エンドポイント。
        // ここが `_ => None` に落ちると、切断後のタブ無効化が黙って効かなくなる。
        let seafile = endpoint_profile_of(&VirtualPath::Seafile {
            host: "h".into(),
            port: 443,
            user: "a@example.com".into(),
            path: "/repo".into(),
            secure: true,
        })
        .unwrap();
        assert!(seafile.same_endpoint(
            &crate::infrastructure::seafile_filesystem::endpoint_profile(
                "h",
                443,
                "a@example.com",
                true
            )
        ));
        assert!(!seafile.same_endpoint(
            &crate::infrastructure::seafile_filesystem::endpoint_profile(
                "h",
                443,
                "b@example.com",
                true
            )
        ));
        assert!(!seafile.same_endpoint(
            &crate::infrastructure::seafile_filesystem::endpoint_profile(
                "h",
                80,
                "a@example.com",
                false
            )
        ));

        // ftp / ftps は別エンドポイント。
        let ftps = endpoint_profile_of(&VirtualPath::Ftp {
            host: "h".into(),
            port: 21,
            user: "u".into(),
            path: "/".into(),
            secure: true,
        })
        .unwrap();
        assert!(
            !ftps.same_endpoint(&crate::infrastructure::ftp_filesystem::endpoint_profile(
                "h", 21, "u", false
            ))
        );
    }

    #[test]
    fn test_endpoint_profile_of_ignores_non_connection_paths() {
        // ローカルや疑似ルートは接続ではないので、削除の巻き添えにしない。
        assert!(endpoint_profile_of(&VirtualPath::from_string("C:\\tmp")).is_none());
        assert!(endpoint_profile_of(&VirtualPath::from_string("home://")).is_none());
        assert!(endpoint_profile_of(&VirtualPath::from_string(r"\\server\share")).is_none());
    }

    #[test]
    fn test_prefill_secure_follows_the_scheme() {
        // TLS の有無はスキームで決まる。取り違えると編集で平文へ落ちる（FTPS → FTP）。
        assert_eq!(
            Prefill::from_profile(&profile("ftps", "h", 990, None)).secure,
            Some(true)
        );
        assert_eq!(
            Prefill::from_profile(&profile("ftp", "h", 21, None)).secure,
            Some(false)
        );
        assert_eq!(
            Prefill::from_profile(&profile("davs", "h", 443, None)).secure,
            Some(true)
        );
        assert_eq!(
            Prefill::from_profile(&profile("webdav", "h", 80, None)).secure,
            Some(false)
        );
        // S3 は**短いほうが HTTPS**（FTP / WebDAV とは逆）。
        assert_eq!(
            Prefill::from_profile(&profile("s3", "h", 443, None)).secure,
            Some(true)
        );
        assert_eq!(
            Prefill::from_profile(&profile("s3http", "h", 80, None)).secure,
            Some(false)
        );
        // Seafile も短いほうが HTTPS。
        assert_eq!(
            Prefill::from_profile(&profile("seafile", "h", 443, None)).secure,
            Some(true)
        );
        assert_eq!(
            Prefill::from_profile(&profile("seafilehttp", "h", 80, None)).secure,
            Some(false)
        );
    }

    #[test]
    fn test_prefill_carries_host_port_and_user() {
        let p = profile("sftp", "host.example", 2222, Some("alice"));
        let prefill = Prefill::from_profile(&p);
        assert_eq!(prefill.host, Some("host.example"));
        assert_eq!(prefill.port, Some(2222));
        assert_eq!(prefill.user, Some("alice"));
    }

    #[test]
    fn test_prefill_none_leaves_every_field_empty() {
        // 新規接続では各ダイアログの既定値（既定ポート等）が効くよう、すべて None を渡す。
        let prefill = Prefill::none();
        assert!(prefill.host.is_none());
        assert!(prefill.port.is_none());
        assert!(prefill.user.is_none());
        assert!(prefill.secure.is_none());
    }

    #[test]
    fn root_has_no_bucket_to_probe() {
        // ルートから始める接続はバケット一覧の権限が要るので `ListBuckets` で検証する。
        assert_eq!(probe_bucket_from_path("/"), None);
        assert_eq!(probe_bucket_from_path(""), None);
    }

    #[test]
    fn first_segment_is_the_bucket() {
        assert_eq!(
            probe_bucket_from_path("/my-bucket"),
            Some("my-bucket".to_string())
        );
        assert_eq!(
            probe_bucket_from_path("/my-bucket/photos/2026"),
            Some("my-bucket".to_string()),
            "キーがあってもバケットは先頭 1 セグメントだけ"
        );
    }
}
