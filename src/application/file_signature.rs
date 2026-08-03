//! デジタル署名（Authenticode）の検証結果を表す型と、検証の依頼口（#1240）。
//!
//! 実装は `infrastructure::authenticode`（`WinVerifyTrust` 直叩き）で、ここには Win32 の型を
//! 持ち込まない。ジョブ（`application`）は [`SignatureVerifier`] だけを知り、具体実装は
//! `presentation` が注入する（`PreviewResolver` と同じ形）。テストがスタブを差し込めるのも
//! この分離による。
//!
//! **ローカルファイル限定。** `WinVerifyTrust` は実ファイルパスを要求するため、クラウド・
//! アーカイブ内・接続型 FS は対象外（#643 のハッシュは `open_read` で全 FS を通す）。判定は
//! 「対象パスがローカルか」ではなく**呼び出し側がこの検証器を渡すかどうか**で表す——パスの
//! 見た目で判定するとアーカイブ内の項目（絶対パスに見える）を取り違える。

use crate::domain::error::AppError;
use std::path::Path;
use std::time::SystemTime;

/// 署名の信頼判定。
///
/// **`WinVerifyTrust` の HRESULT をそのまま UI へ出さない。** 「有効／無効」の二値でもない——
/// 「署名が無い」と「署名が壊れている」と「ルートが信頼されていない」は、利用者が取るべき
/// 行動がそれぞれ違う（#643 の「読み取れません」と「一致しません」を分けたのと同じ理由で、
/// 弱い事実を強い主張に丸めない）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignatureTrust {
    /// 署名が有効で、証明書チェーンも信頼されている。
    Trusted,
    /// 署名が付いていない。
    NoSignature,
    /// この形式は Authenticode の対象外（署名を持ちようがない）。
    NotApplicable,
    /// 署名はあるが読み取れない／壊れている。
    Malformed,
    /// 署名後にファイルが改変されている（ダイジェスト不一致）。
    BadDigest,
    /// 証明書チェーンのルートが信頼されていない（自己署名・社内 CA など）。
    UntrustedRoot,
    /// 明示的に信頼しないと設定されている。
    ExplicitDistrust,
    /// 証明書の有効期限が切れている（タイムスタンプでも救済されなかった）。
    Expired,
    /// 証明書が失効している。
    Revoked,
    /// 失効情報を取得できなかった（＝失効しているかどうかが分からない）。
    RevocationUnavailable,
    /// チェーンを構築できない・用途が合わない等、上のどれでもない拒否。
    NotTrusted,
    /// 上のどれにも当たらない HRESULT。値を持ち回って UI に出す（握り潰すと
    /// 「なぜ駄目なのか分からない」だけが残る）。
    Other(i32),
}

impl SignatureTrust {
    /// 署名そのものが存在するか。
    ///
    /// 「無い」と「あるが問題がある」を分ける述語で、UI は前者を**署名され得る形式のときだけ**
    /// 表示する（[`is_normally_signed`]）。
    pub fn has_signature(self) -> bool {
        !matches!(self, Self::NoSignature | Self::NotApplicable)
    }
}

/// 1 ファイル分の署名検証結果。
///
/// `chain` は署名者 → 中間 CA → ルートの順の表示名。署名が無ければ空。
/// `timestamp` は署名時刻の副署（タイムスタンプ）で、付いていなければ `None`
/// （**「署名した時刻」ではない**——タイムスタンプが無い署名は証明書の期限切れとともに
/// 検証できなくなるため、有無そのものが情報になる）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureReport {
    pub trust: SignatureTrust,
    pub chain: Vec<String>,
    pub timestamp: Option<SystemTime>,
    /// ファイルに埋め込まれた署名ではなく、**カタログ**の署名で検証したか。
    ///
    /// Windows のシステムバイナリやドライバーはカタログでのみ署名される。利用者に伝える
    /// 意味があるのは、**カタログ署名はファイルに付いて回らない**ため——別のマシンへ
    /// コピーすると同じファイルが「署名されていません」になる。配布物の検証という用途では
    /// 埋め込み署名と同一には扱えない。
    pub catalog: bool,
}

/// ファイルの実体を指す目印。
///
/// **サイズと更新日時では実体を特定できない。** 同じサイズのファイルへ差し替えて更新日時を
/// 元に戻せば一致してしまう（時刻を保存するコピーでも起こる）。ボリューム連番とファイル ID は
/// 差し替えで必ず変わり、変更時刻（`ChangeTime`）は**更新日時を書き戻す操作そのもの**でも
/// 進むため、両方を持って初めて「同じ実体のままか」を言える。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    /// ボリューム連番。別ドライブの同 ID と混同しないために持つ。
    pub volume: u64,
    /// 128 bit のファイル ID。**差し替え（削除→作成・リネーム）で必ず変わる。**
    pub file_id: [u8; 16],
    pub size: u64,
    pub last_write: i64,
    /// 変更時刻。`SetFileTime` で更新日時を書き戻しても**これは進む**ので、
    /// 「中身を上書きして日時を戻す」も検出できる。
    pub change_time: i64,
}

/// ファイルの署名検証を依頼する口。
///
/// **UI スレッドから呼んではならない。** 失効確認（CRL / OCSP）でネットワークに出るため、
/// 実装は秒単位でブロックしうる（#1198 / #1206 / #1214 と同じ轍）。呼び出しは `JobManager` の
/// ジョブスレッドからに限る。
pub trait SignatureVerifier: Send + Sync {
    fn verify(&self, path: &Path) -> Result<SignatureReport, AppError>;

    /// 実体の目印を撮る。取れなければ `None`（＝突き合わせ不能）。
    ///
    /// 署名検証と同じ trait に置いてあるのは、**この目印が要る理由が署名検証そのものだから**。
    /// ハッシュは `FileSystem::open_read` のストリームから、署名は `WinVerifyTrust` が
    /// パスから開き直したファイルから採るので、両者の間に差し替えられると別の実体の結果が
    /// 1 行に並ぶ。呼び出し側は前後で撮って突き合わせる。
    fn identity(&self, path: &Path) -> Option<FileIdentity>;
}

/// 通常 Authenticode 署名が付く形式か（拡張子で判定）。
///
/// **この判定が制御するのは「署名されていません」と言うかどうかだけで、署名の検出そのものは
/// 拡張子に依存しない。** 署名が実際に付いていれば、どんな拡張子でも結果を出す。写真や
/// テキストに対して毎回「署名されていません」と出すのは、事実ではあっても検証の役に立たない
/// 雑音で、OS のプロパティシートも署名を持つファイルにしか「デジタル署名」タブを出さない。
pub fn is_normally_signed(name: &str) -> bool {
    // 実行形式・インストーラー・スクリプト・パッケージ。配布物として受け取り、署名の有無が
    // そのまま判断材料になるものだけを挙げる。
    const SIGNED_EXTENSIONS: &[&str] = &[
        "exe",
        "dll",
        "sys",
        "ocx",
        "cpl",
        "scr",
        "efi",
        "msi",
        "msp",
        "msm",
        "cab",
        "cat",
        "appx",
        "appxbundle",
        "msix",
        "msixbundle",
        "ps1",
        "psm1",
        "psd1",
        "vbs",
        "js",
        "wsf",
    ];
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let ext = ext.to_ascii_lowercase();
    SIGNED_EXTENSIONS.contains(&ext.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 「署名が無い」と「対象外」だけが署名を持たない。**残りはすべて「署名はある」側**——
    /// 取り違えると、改変されたファイル（`BadDigest`）を「署名されていません」と表示して
    /// しまい、最も伝えるべき事実が消える。
    #[test]
    fn only_missing_and_inapplicable_lack_a_signature() {
        for trust in [SignatureTrust::NoSignature, SignatureTrust::NotApplicable] {
            assert!(!trust.has_signature(), "{trust:?}");
        }
        for trust in [
            SignatureTrust::Trusted,
            SignatureTrust::Malformed,
            SignatureTrust::BadDigest,
            SignatureTrust::UntrustedRoot,
            SignatureTrust::ExplicitDistrust,
            SignatureTrust::Expired,
            SignatureTrust::Revoked,
            SignatureTrust::RevocationUnavailable,
            SignatureTrust::NotTrusted,
            SignatureTrust::Other(-1),
        ] {
            assert!(trust.has_signature(), "{trust:?}");
        }
    }

    #[test]
    fn executables_and_installers_are_normally_signed() {
        for name in [
            "setup.exe",
            "SETUP.EXE",
            "driver.sys",
            "package.msi",
            "update.cab",
            "tool.ps1",
            "app.msix",
        ] {
            assert!(is_normally_signed(name), "{name}");
        }
    }

    /// 拡張子を持たないもの・データファイルは対象外。**ここが true に転ぶと、写真 1 枚ごとに
    /// 「署名されていません」が並ぶ。**
    #[test]
    fn data_files_are_not_normally_signed() {
        for name in [
            "photo.jpg",
            "notes.txt",
            "archive.zip",
            "README",
            "",
            ".gitignore",
        ] {
            assert!(!is_normally_signed(name), "{name}");
        }
    }
}
