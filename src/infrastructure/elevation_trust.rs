//! 「このパスを管理者として起動してよいか」を DACL で判定する（#1360 / PR #1629 のレビュー）。
//!
//! # なぜ絶対パスでは足りないか
//!
//! [`resolve_program`](crate::infrastructure::process_launch::resolve_program) は現在
//! ディレクトリを探索から外すが、**絶対パスであることは信頼境界にならない**。`PATH` には
//! 利用者が書き換えられるディレクトリが普通に載っている。実測（2026-08-14 / この開発機）:
//!
//! - `wt.exe` は**ユーザー PATH にしか無く**、実体は
//!   `%LOCALAPPDATA%\Microsoft\WindowsApps\wt.exe`＝**本人が FullControl** を持つ場所。
//! - 「マシン PATH（`HKLM`）なら安全」も成立しない——この機のマシン PATH には
//!   `C:\home\bin\nodejs` と `C:\Users\<user>\AppData\Local\nvm` が入っていた。
//!
//! つまり「どのレジストリから来た `PATH` か」では決められず、**解決先そのものの ACL を見る**
//! しかない。非管理者が差し替えられる実体を `runas` に渡すと、利用者は意図した端末のつもりで
//! 別のバイナリへ UAC の同意を与えることになる（＝権限昇格の踏み台）。
//!
//! # 判定
//!
//! 対象ファイルと**ルートまでの全ての親ディレクトリ**について、次の 2 つを見る。どちらか
//! 一方でも欠けると穴になる。
//!
//! 1. **DACL**: 書き換えにつながる権限を [`TRUSTED_SIDS`] 以外へ与えている許可 ACE が無いこと。
//! 2. **所有者**: 所有者自身が [`TRUSTED_SIDS`] であること。**所有者は DACL に何が書いてあっても
//!    暗黙に `WRITE_DAC` を持つ**ので、DACL だけ見ると次の手で抜けられる——自分が所有する
//!    ディレクトリと exe の DACL を「Administrators だけ」に見えるよう書き換えておけば
//!    1 を通過でき、起動の直前に所有者権限で DACL を戻して中身を差し替えられる
//!    （PR #1629 のレビュー指摘）。
//!
//! 親を全部見るのは、`C:\a\b\pwsh.exe` の `b` を作り直せるならファイル自身の ACL は
//! 意味を持たないため。
//!
//! # 限界（承知のうえで採っている）
//!
//! - **TOCTOU**: 判定と `ShellExecuteExW` の間に差し替えられる余地は残る。ただし攻撃者は
//!   その時点で既にそのユーザー権限を持つ必要があり、「書ける場所は最初から使わない」ことで
//!   仕込みの置き場所そのものを潰している。
//! - 判定に使うのは DACL だけで、リンク先の追跡や整合性レベル（IL）は見ない。
//! - 非昇格の起動経路には**適用しない**。同じユーザー権限で動くものが差し替わるだけで、
//!   権限の昇格にならないため。

use std::path::Path;
use windows::Win32::Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
};
use windows::core::{PCWSTR, PWSTR};

/// この SID にだけは書き換え権限があってよい。いずれも**管理者でなければなれない**主体。
///
/// - `S-1-5-32-544`: Administrators
/// - `S-1-5-18`: LocalSystem
/// - `S-1-5-80-956008885-…`: TrustedInstaller（Windows のコンポーネントはこれが所有する）
///
/// `CREATOR OWNER`（`S-1-3-0`）は入れない。継承専用 ACE としてなら無視されるが
/// （[`INHERIT_ONLY_ACE_FLAG`]）、実体に効く形で載っているなら誰が所有者かに依存してしまう。
const TRUSTED_SIDS: &[&str] = &[
    "S-1-5-32-544",
    "S-1-5-18",
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
];

/// `ACE_HEADER::AceType` の `ACCESS_ALLOWED_ACE_TYPE`。拒否 ACE は「書ける」根拠にならないので
/// 見るのは許可 ACE だけ。
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0x00;

/// `ACE_HEADER::AceFlags` の `INHERIT_ONLY_ACE`。この ACE は**その objects 自身には効かない**
/// （子へ配るためだけに置かれている）ので判定から外す。`Program Files` の `CREATOR OWNER` が
/// これに当たり、外さないと管理者専用のディレクトリまで「書ける」と読んでしまう。
const INHERIT_ONLY_ACE_FLAG: u8 = 0x08;

/// **その要素そのものを差し替えられる**権限（ファイル・ディレクトリに共通）。
///
/// `DELETE` は消して置き直せる。`WRITE_DAC` / `WRITE_OWNER` は ACL を書き換えて後から
/// 何でもできるようにできるので、実質同じ。
const REPLACE_RIGHTS: u32 = 0x0001_0000      // DELETE
    | 0x0004_0000                            // WRITE_DAC
    | 0x0008_0000                            // WRITE_OWNER
    | 0x1000_0000; // GENERIC_ALL

/// 起動する**実行ファイル自身**について危険な権限。中身を上書きできれば十分。
const LEAF_RIGHTS: u32 = REPLACE_RIGHTS
    | 0x0000_0002                            // FILE_WRITE_DATA
    | 0x0000_0004                            // FILE_APPEND_DATA
    | 0x4000_0000; // GENERIC_WRITE

/// **途中のディレクトリ**について危険な権限。
///
/// ここで `FILE_ADD_FILE`（`0x2`）/ `FILE_ADD_SUBDIRECTORY`（`0x4`）を数えてはいけない。
/// `C:\` の既定 ACL は `Authenticated Users` に「フォルダーの作成」を与えているので、
/// これを危険に数えると**あらゆるパスが信頼できないことになる**（実際、最初の実装は
/// System32 まで弾いた）。既にあるディレクトリを差し替えられるかどうかが問題なので、
/// 見るのは「その要素自身を消せるか」（[`REPLACE_RIGHTS`]）と、
/// 「子を消せるか」（`FILE_DELETE_CHILD`——子自身の DACL を迂回できる）。
const DIRECTORY_RIGHTS: u32 = REPLACE_RIGHTS | 0x0000_0040; // FILE_DELETE_CHILD

/// `path` を管理者として起動してよいか。
///
/// ファイル自身とルートまでの全ての親ディレクトリを見て、**どれか 1 つでも**非管理者が
/// 差し替えられるなら `false`。
pub fn is_admin_only_writable(path: &Path) -> bool {
    first_untrusted(path).is_none()
}

/// 信頼できない最初の要素（ファイル自身か、いずれかの親）。全部信頼できるなら `None`。
///
/// 判定結果そのものより**どこで落ちたか**が要るので分けてある（`is_admin_only_writable` が
/// false を返しただけでは、System32 を弾いているのか意図どおり `%LOCALAPPDATA%` を
/// 弾いているのかが分からない）。
pub fn first_untrusted(path: &Path) -> Option<std::path::PathBuf> {
    let mut current = Some(path);
    let mut leaf = true;
    while let Some(target) = current {
        let rights = if leaf { LEAF_RIGHTS } else { DIRECTORY_RIGHTS };
        match element_verdict(target, rights) {
            Some(verdict) if verdict.is_trusted() => {}
            Some(verdict) => {
                log::warn!(
                    "elevation_trust: 非管理者が差し替えられる: {} (所有者={} / DACL 許可={})",
                    target.display(),
                    verdict.owner,
                    verdict.dacl_grants_non_admin
                );
                return Some(target.to_path_buf());
            }
            None => {
                // security 情報を読めない実体は昇格に使わない（安全側へ倒す）。
                log::warn!(
                    "elevation_trust: security 情報を読めない: {}",
                    target.display()
                );
                return Some(target.to_path_buf());
            }
        }
        leaf = false;
        current = target.parent();
    }
    None
}

/// パス要素 1 つの判定材料。**所有者と DACL の両方**が要る。
#[derive(Debug)]
struct ElementVerdict {
    /// 所有者の SID 文字列（読めなければ空）。
    owner: String,
    /// DACL が [`TRUSTED_SIDS`] 以外へ危険な権限を与えているか。
    dacl_grants_non_admin: bool,
}

impl ElementVerdict {
    /// 所有者が信頼できる主体で、かつ DACL が非管理者へ危険な権限を与えていないこと。
    ///
    /// **所有者だけで落とせる**のがこの判定の肝。所有者は DACL に関わらず暗黙の `WRITE_DAC`
    /// を持つので、DACL が綺麗に見えても後から書き戻せる。
    fn is_trusted(&self) -> bool {
        is_trusted(&self.owner) && !self.dacl_grants_non_admin
    }
}

/// `path` の所有者と DACL を 1 回の呼び出しで読む。読めなければ `None`。
fn element_verdict(path: &Path, rights: u32) -> Option<ElementVerdict> {
    let wide = crate::infrastructure::process_launch::to_wide(path.as_os_str());
    let mut owner = PSID::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut psd = PSECURITY_DESCRIPTOR::default();

    // SAFETY: `wide` は NUL 終端で呼び出し中は生存している。`psd` は成功時にだけ確保され、
    //         この関数を抜ける前に必ず `LocalFree` する。`owner` / `dacl` は `psd` の内部を
    //         指すので個別には解放しない。
    unsafe {
        let status = GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            &mut psd,
        );
        if status != ERROR_SUCCESS {
            return None;
        }

        let owner = sid_to_string(owner);

        // DACL が NULL＝誰でも全アクセス（保護されていない）。
        let Some(dacl) = dacl.as_ref() else {
            let _ = LocalFree(Some(HLOCAL(psd.0)));
            return Some(ElementVerdict {
                owner,
                dacl_grants_non_admin: true,
            });
        };

        let mut dacl_grants_non_admin = false;
        for index in 0..dacl.AceCount as u32 {
            let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
            if GetAce(dacl, index, &mut ace).is_err() {
                continue;
            }
            let header = &*(ace as *const ACE_HEADER);
            if header.AceType != ACCESS_ALLOWED_ACE_TYPE {
                continue;
            }
            if header.AceFlags & INHERIT_ONLY_ACE_FLAG != 0 {
                continue;
            }
            let allowed = &*(ace as *const ACCESS_ALLOWED_ACE);
            if allowed.Mask & rights == 0 {
                continue;
            }
            let sid = PSID(&raw const allowed.SidStart as *mut std::ffi::c_void);
            if !is_trusted(&sid_to_string(sid)) {
                dacl_grants_non_admin = true;
                break;
            }
        }

        let _ = LocalFree(Some(HLOCAL(psd.0)));
        Some(ElementVerdict {
            owner,
            dacl_grants_non_admin,
        })
    }
}

/// SID 文字列が [`TRUSTED_SIDS`] のどれかか。読めなかった SID は信頼しない。
fn is_trusted(sid: &str) -> bool {
    !sid.is_empty() && TRUSTED_SIDS.contains(&sid)
}

/// SID を `S-1-5-…` 形式の文字列にする。失敗したら空文字（＝信頼しない側へ倒れる）。
fn sid_to_string(sid: PSID) -> String {
    let mut raw = PWSTR::null();
    // SAFETY: `sid` は DACL 内の有効な SID を指す。成功時だけ `raw` が確保され、その場で解放する。
    unsafe {
        if ConvertSidToStringSidW(sid, &mut raw).is_err() || raw.is_null() {
            return String::new();
        }
        let text = raw.to_string().unwrap_or_default();
        let _ = LocalFree(Some(HLOCAL(raw.0 as *mut _)));
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// システムディレクトリの実体は管理者しか差し替えられない。ここが `false` になると
    /// 昇格ターミナルの最後の砦（`powershell.exe`）まで落ちるので、**この判定の基準点**。
    #[test]
    fn system32_binaries_are_admin_only() {
        let cmd = Path::new(r"C:\Windows\System32\cmd.exe");
        assert!(cmd.is_file(), "前提: {} が在ること", cmd.display());
        assert_eq!(
            first_untrusted(cmd),
            None,
            "System32 の実体を信頼できないと判定している（落ちた要素は上に出る）"
        );
    }

    /// **途中のディレクトリと末端のファイルで見る権限を分けている理由**を固定する。
    ///
    /// `C:\` の既定 ACL は `Authenticated Users` に「フォルダーの作成」
    /// （`FILE_ADD_SUBDIRECTORY`＝`FILE_APPEND_DATA` と同じビット）を与えている。末端と
    /// 同じマスクで見ると `C:\` が「差し替え可能」になり、**配下のあらゆるパスが信頼
    /// できなくなる**（最初の実装はこれで System32 まで弾いた）。既にあるディレクトリを
    /// 差し替えられるかどうかは別の権限で決まるので、ディレクトリでは数えない。
    #[test]
    fn directories_and_files_are_judged_by_different_rights() {
        let root = Path::new(r"C:\");
        assert!(
            !element_verdict(root, DIRECTORY_RIGHTS)
                .expect("C:\\ の security 情報")
                .dacl_grants_non_admin,
            "ルートを差し替え可能と判定している（配下の全パスが信頼できなくなる）"
        );
        assert!(
            element_verdict(root, LEAF_RIGHTS)
                .expect("C:\\ の security 情報")
                .dacl_grants_non_admin,
            "この差が出ないなら 2 つのマスクを分ける意味が無い"
        );
    }

    /// **所有者は DACL に何が書いてあっても暗黙の `WRITE_DAC` を持つ**（PR #1629 のレビュー）。
    ///
    /// 自分が所有する exe の DACL を「Administrators だけ」に見えるよう書き換えれば DACL の
    /// 検査は通ってしまうが、所有者は起動の直前に DACL を戻して中身を差し替えられる。
    /// **DACL が綺麗でも所有者で落ちる**ことをここで固定する——この 1 本が無いと、
    /// 所有者の取得を消しても他のテストは全部緑のままになる。
    #[test]
    fn a_clean_dacl_does_not_save_a_file_owned_by_the_user() {
        let dir = tempfile::TempDir::new().expect("一時ディレクトリ");
        let exe = dir.path().join("planted.exe");
        std::fs::write(&exe, b"MZ").expect("書き込み");

        // 継承を切り、Administrators だけに許可を与える＝DACL 上は「管理者専用」に見える。
        let status = std::process::Command::new("icacls")
            .arg(&exe)
            .args(["/inheritance:r", "/grant", "*S-1-5-32-544:(F)"])
            .status()
            .expect("icacls の起動");
        assert!(status.success(), "icacls が失敗した（材料を組めていない）");

        let verdict = element_verdict(&exe, LEAF_RIGHTS).expect("security 情報");
        assert!(
            !verdict.dacl_grants_non_admin,
            "前提: DACL 上は管理者専用に見えること（見えないならこのテストは何も試していない）"
        );
        assert!(
            !is_trusted(&verdict.owner),
            "前提: 所有者が本人であること（所有者={}）",
            verdict.owner
        );
        assert!(
            !verdict.is_trusted(),
            "DACL が綺麗なだけで信頼してしまっている（所有者の暗黙 WRITE_DAC を見ていない）"
        );
    }

    /// 利用者が作れる場所（`%TEMP%` 配下）は信頼しない。**この判定が実際に何かを弾く**ことの
    /// 確認で、ここが緑にならないと「全部信頼」と同じ意味になる。
    #[test]
    fn user_writable_locations_are_rejected() {
        let dir = tempfile::TempDir::new().expect("一時ディレクトリ");
        let exe = dir.path().join("planted.exe");
        std::fs::write(&exe, b"MZ").expect("書き込み");
        assert!(
            !is_admin_only_writable(&exe),
            "本人が作ったファイルを信頼できると判定している: {}",
            exe.display()
        );
    }

    /// 親が書き換えられるなら、ファイル自身の ACL は意味を持たない（作り直せる）。
    /// ファイルだけ見る実装だとここが漏れる。
    #[test]
    fn a_writable_parent_makes_the_file_untrusted() {
        let dir = tempfile::TempDir::new().expect("一時ディレクトリ");
        let nested = dir.path().join("sub");
        std::fs::create_dir(&nested).expect("作成");
        let exe = nested.join("planted.exe");
        std::fs::write(&exe, b"MZ").expect("書き込み");
        assert!(!is_admin_only_writable(&exe));
    }

    /// 存在しないパスは「判定できない」＝信頼しない。
    #[test]
    fn unknown_paths_are_not_trusted() {
        assert!(!is_admin_only_writable(Path::new(
            r"C:\nextfiler-no-such-dir\no-such.exe"
        )));
    }

    /// 信頼する主体は管理者になれるものだけ。ここへ `Users`（`S-1-5-32-545`）や
    /// `Everyone`（`S-1-1-0`）が紛れ込むと判定が空回りする。
    #[test]
    fn only_admin_level_principals_are_trusted() {
        assert!(is_trusted("S-1-5-32-544"), "Administrators");
        assert!(is_trusted("S-1-5-18"), "LocalSystem");
        for loose in ["S-1-5-32-545", "S-1-1-0", "S-1-5-11", "S-1-3-0", ""] {
            assert!(!is_trusted(loose), "{loose} を信頼してはいけない");
        }
    }

    /// 実際の 3 候補がこの判定でどちらへ倒れるかを出す（#1360 の実測を再現する手段）。
    ///
    /// 答えは環境で変わる（`wt.exe` がユーザー配下か Program Files 配下か等）ので assert は
    /// 置かない。`cargo test --lib report_terminal_candidate_trust -- --ignored --nocapture`
    /// で人が読むためのもの。
    #[test]
    #[ignore]
    fn report_terminal_candidate_trust() {
        use crate::infrastructure::process_launch::resolve_program;

        for name in ["wt.exe", "pwsh.exe", "powershell.exe"] {
            match resolve_program(name) {
                Some(resolved) => {
                    let path = std::path::PathBuf::from(&resolved);
                    match first_untrusted(&path) {
                        None => println!("{name:<16} 信頼できる   {}", path.display()),
                        Some(bad) => println!(
                            "{name:<16} 信頼できない {} （落ちた要素: {}）",
                            path.display(),
                            bad.display()
                        ),
                    }
                }
                None => println!("{name:<16} 解決できない"),
            }
        }
    }
}
