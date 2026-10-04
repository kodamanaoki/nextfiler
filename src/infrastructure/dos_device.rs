//! ドライブ文字の割り当て（`subst` 相当、#1414）。
//!
//! `DefineDosDeviceW` / `QueryDosDeviceW` の薄い包み。管理者権限は要らず、呼び出しは即座に
//! 戻る（実測 0ms）ので UI スレッドから呼んでよい。
//!
//! **同じ文字へ再度 Define すると上に積まれる**（実測: `\??\C:\Windows` と `\??\C:\tmp\dir`
//! の 2 件）。よって空き判定は `GetLogicalDrives` のビットと `QueryDosDeviceW` の失敗の
//! 両方で行い、[`mount`] の直前にも再確認する。外すときは積まれた中のその定義だけを
//! `DDD_EXACT_MATCH_ON_REMOVE` で外す。
//!
//! 文字は大文字小文字を区別せず、小文字は大文字へ読み替える。英字以外は無効。

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use thiserror::Error;
use windows::Win32::Storage::FileSystem::{
    DDD_EXACT_MATCH_ON_REMOVE, DDD_RAW_TARGET_PATH, DDD_REMOVE_DEFINITION, DEFINE_DOS_DEVICE_FLAGS,
    DefineDosDeviceW, GetLogicalDrives, QueryDosDeviceW,
};
use windows::core::PCWSTR;

use super::win32_path::strip_verbatim_prefix;

/// `QueryDosDeviceW` の受け取りバッファ（`u16` 単位）。長いターゲットに備える。
const QUERY_BUF_LEN: usize = 32768;

/// [`mount`] の失敗。
#[derive(Debug, Error)]
pub enum MountError {
    #[error("invalid drive letter: {0:?}")]
    InvalidLetter(char),
    #[error("drive letter {0}: is already in use")]
    LetterInUse(char),
    #[error("DefineDosDeviceW failed: {0}")]
    Os(windows::core::Error),
}

/// [`unmount`] の失敗。
#[derive(Debug, Error)]
pub enum UnmountError {
    #[error("invalid drive letter: {0:?}")]
    InvalidLetter(char),
    #[error("drive letter is not defined")]
    NotMounted,
    #[error("drive letter is not a subst mapping")]
    NotSubst,
    #[error("DefineDosDeviceW failed: {0}")]
    Os(windows::core::Error),
}

/// `QueryDosDeviceW` の生の先頭定義を通常のパスへ読み替える（純関数）。
///
/// `\??\C:\tmp\dir` → `C:\tmp\dir`、`\??\C:` → `C:\`、`\??\UNC\srv\share\x` →
/// `\\srv\share\x`。`\Device\...` など subst でないものは `None`。
pub fn parse_subst_target(raw: &str) -> Option<PathBuf> {
    let rest = raw.strip_prefix(r"\??\")?;
    if let Some(unc) = rest.strip_prefix(r"UNC\") {
        if unc.is_empty() {
            return None;
        }
        return Some(PathBuf::from(format!(r"\\{unc}")));
    }
    let bytes = rest.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if bytes.len() == 2 {
            return Some(PathBuf::from(format!(r"{rest}\")));
        }
        if bytes[2] == b'\\' {
            return Some(PathBuf::from(rest));
        }
    }
    None
}

fn normalize_letter(letter: char) -> Option<char> {
    letter
        .is_ascii_alphabetic()
        .then(|| letter.to_ascii_uppercase())
}

fn device_name(letter: char) -> Vec<u16> {
    format!("{letter}:").encode_utf16().chain([0]).collect()
}

/// 現在の先頭定義（生の文字列、NUL を含まない）。未定義・失敗は `None`。
fn query_first_definition(letter: char) -> Option<Vec<u16>> {
    let device = device_name(letter);
    let mut buf = vec![0u16; QUERY_BUF_LEN];
    // SAFETY: `device` は NUL 終端の `"X:"`。`buf` は書き込み先の可変バッファ。
    let len = unsafe { QueryDosDeviceW(PCWSTR(device.as_ptr()), Some(&mut buf)) } as usize;
    if len == 0 {
        return None;
    }
    // 返るのは NUL 区切りの列。先頭の 1 つが現在の対応。
    let end = buf.iter().position(|&c| c == 0).unwrap_or(len);
    Some(buf[..end].to_vec())
}

/// `letter:` が `subst` で張られていれば、その実体のパス。subst でない・未定義なら `None`。
pub fn subst_target(letter: char) -> Option<PathBuf> {
    let letter = normalize_letter(letter)?;
    let raw = query_first_definition(letter)?;
    parse_subst_target(&OsString::from_wide(&raw).to_string_lossy())
}

/// `letter:` が空いているか。論理ドライブのビットが立っておらず、DOS デバイスの定義も無いこと。
pub fn is_letter_free(letter: char) -> bool {
    let Some(letter) = normalize_letter(letter) else {
        return false;
    };
    // SAFETY: 引数無し。
    let used = unsafe { GetLogicalDrives() };
    used & (1 << (letter as u8 - b'A')) == 0 && query_first_definition(letter).is_none()
}

/// 空いているドライブ文字（`A..=Z` の昇順）。
pub fn free_drive_letters() -> Vec<char> {
    ('A'..='Z').filter(|c| is_letter_free(*c)).collect()
}

/// `letter:` を `target` のディレクトリへ割り当てる（`subst` 相当）。
///
/// 埋まっていれば何も触らず [`MountError::LetterInUse`]。`\\?\` / `\\?\UNC\` 付きの
/// `target` は通常表記へ戻してから渡す。
///
/// `target` が別の `subst` ドライブ上なら、**連鎖を実体まで解いてから**張る
/// （[`resolve_subst_chain`]）。DOS デバイスは名前空間のリンクで、`M:` → `E:\sub` と張ると
/// `M:` は `E:` に依存したまま残り、`E:` を外した瞬間に `M:` も行き先を失う（PR#2457 レビュー
/// P2）。実体へ張っておけば、どの文字をどの順で外しても他の文字は影響を受けない。
pub fn mount(letter: char, target: &Path) -> Result<(), MountError> {
    let letter = normalize_letter(letter).ok_or(MountError::InvalidLetter(letter))?;
    if !is_letter_free(letter) {
        return Err(MountError::LetterInUse(letter));
    }
    let units: Vec<u16> = target.as_os_str().encode_wide().collect();
    let plain = PathBuf::from(OsString::from_wide(&strip_verbatim_prefix(&units)));
    let resolved = resolve_subst_chain(&plain);
    let mut wide: Vec<u16> = resolved.as_os_str().encode_wide().collect();
    wide.push(0);
    let device = device_name(letter);
    // SAFETY: どちらも NUL 終端。
    unsafe {
        DefineDosDeviceW(
            DEFINE_DOS_DEVICE_FLAGS(0),
            PCWSTR(device.as_ptr()),
            PCWSTR(wide.as_ptr()),
        )
    }
    .map_err(MountError::Os)
}

/// `subst` の連鎖を辿る上限（`resource_key` と同じ値。循環を追いかけない）。
const MAX_SUBST_HOPS: usize = 4;

/// `path` が `subst` ドライブ上なら、実体のパスへ読み替える（連鎖は実体まで辿る）。
/// subst でないドライブ・UNC・上限を超えた連鎖は、その時点のパスのまま返す。
pub fn resolve_subst_chain(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    for _ in 0..MAX_SUBST_HOPS {
        match subst_target_of_path(&current) {
            Some(real) => current = real,
            None => break,
        }
    }
    current
}

/// `X:\a\b` の `X:` が subst なら `<実体>\a\b`。ドライブ文字で始まらない・subst でなければ `None`。
fn subst_target_of_path(path: &Path) -> Option<PathBuf> {
    let text = path.to_str()?;
    let mut chars = text.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    if chars.next() != Some(':') {
        return None;
    }
    let mut joined = subst_target(letter)?;
    let rest = text[2..].trim_start_matches(['\\', '/']);
    if !rest.is_empty() {
        joined.push(rest);
    }
    Some(joined)
}

/// `letter:` の `subst` 割り当てを外す。subst でなければ（実ボリューム・ネットワークドライブ等）
/// 何も触らず [`UnmountError::NotSubst`]、未定義なら [`UnmountError::NotMounted`]。
pub fn unmount(letter: char) -> Result<(), UnmountError> {
    let letter = normalize_letter(letter).ok_or(UnmountError::InvalidLetter(letter))?;
    let mut raw = query_first_definition(letter).ok_or(UnmountError::NotMounted)?;
    // subst かどうかの判定は [`subst_target`]（＝ UI の掲載条件）と同じ 1 つの規則で行う。
    // `\??\` 始まりだけで通すと、`\??\Volume{…}\` のように UI には「解除」を出さない定義を
    // コマンドやメッセージ経由で外せてしまう。
    if parse_subst_target(&OsString::from_wide(&raw).to_string_lossy()).is_none() {
        return Err(UnmountError::NotSubst);
    }
    raw.push(0);
    let device = device_name(letter);
    // SAFETY: どちらも NUL 終端。生の先頭定義をそのまま渡して、その 1 件だけを外す。
    unsafe {
        DefineDosDeviceW(
            DDD_REMOVE_DEFINITION | DDD_EXACT_MATCH_ON_REMOVE | DDD_RAW_TARGET_PATH,
            PCWSTR(device.as_ptr()),
            PCWSTR(raw.as_ptr()),
        )
    }
    .map_err(UnmountError::Os)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// 文字を張るテストを**テスト全体で**直列にする。張る瞬間だけ守っても、あるテストが外した
    /// 文字を別のテストがすぐ張り直すと、前者の「外した後は未定義」の表明が崩れる。
    static LETTER_LOCK: Mutex<()> = Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        LETTER_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 空き文字を取って mount し、Drop で必ず外す。呼ぶ側は [`serial`] を握っていること。
    struct Mounted(char);

    impl Mounted {
        fn new(target: &Path) -> Option<Self> {
            for letter in free_drive_letters().into_iter().rev() {
                if mount(letter, target).is_ok() {
                    return Some(Self(letter));
                }
            }
            None
        }
    }

    impl Drop for Mounted {
        fn drop(&mut self) {
            let _ = unmount(self.0);
        }
    }

    fn definition_count(letter: char) -> usize {
        let device = device_name(letter);
        let mut buf = vec![0u16; QUERY_BUF_LEN];
        // SAFETY: NUL 終端の入力と書き込み先バッファ。
        let len = unsafe { QueryDosDeviceW(PCWSTR(device.as_ptr()), Some(&mut buf)) } as usize;
        buf[..len]
            .split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .count()
    }

    #[test]
    fn parse_subst_target_drive_unc_and_root() {
        let p = |s| parse_subst_target(s).map(|p| p.as_os_str().to_string_lossy().into_owned());
        assert_eq!(p(r"\??\C:\tmp\dir").as_deref(), Some(r"C:\tmp\dir"));
        assert_eq!(p(r"\??\C:").as_deref(), Some(r"C:\"));
        assert_eq!(p(r"\??\C:\").as_deref(), Some(r"C:\"));
        assert_eq!(
            p(r"\??\UNC\localhost\C$\tmp").as_deref(),
            Some(r"\\localhost\C$\tmp")
        );
    }

    #[test]
    fn parse_subst_target_rejects_non_subst_forms() {
        assert_eq!(parse_subst_target(r"\Device\HarddiskVolume3"), None);
        assert_eq!(
            parse_subst_target(r"\Device\LanmanRedirector\;Z:000\srv\share"),
            None
        );
        assert_eq!(parse_subst_target(r"\??\Volume{1234}\"), None);
        assert_eq!(parse_subst_target(r"\??\UNC\"), None);
        assert_eq!(parse_subst_target(r"C:\tmp"), None);
        assert_eq!(parse_subst_target(""), None);
    }

    #[test]
    fn mount_then_unmount_roundtrip() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let Some(m) = Mounted::new(dir.path()) else {
            eprintln!("空きドライブレターが無いため測れない");
            return;
        };
        let letter = m.0;
        let target = subst_target(letter).expect("subst として読める");
        assert_eq!(
            target.as_os_str().to_ascii_lowercase(),
            dir.path().as_os_str().to_ascii_lowercase()
        );
        std::fs::write(PathBuf::from(format!(r"{letter}:\hello.txt")), b"x").unwrap();
        assert!(dir.path().join("hello.txt").exists());
        unmount(letter).unwrap();
        assert!(is_letter_free(letter));
        assert!(matches!(unmount(letter), Err(UnmountError::NotMounted)));
    }

    #[test]
    fn mount_refuses_taken_letter() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let Some(m) = Mounted::new(dir.path()) else {
            eprintln!("空きドライブレターが無いため測れない");
            return;
        };
        assert_eq!(definition_count(m.0), 1);
        let err = mount(m.0, Path::new(r"C:\Windows")).unwrap_err();
        assert!(
            matches!(err, MountError::LetterInUse(c) if c == m.0),
            "{err:?}"
        );
        assert_eq!(definition_count(m.0), 1, "定義が積まれていない");
        // 小文字でも同じ文字として扱う。
        let err = mount(m.0.to_ascii_lowercase(), Path::new(r"C:\Windows")).unwrap_err();
        assert!(matches!(err, MountError::LetterInUse(_)), "{err:?}");
    }

    #[test]
    fn unmount_refuses_non_subst() {
        let Ok(drive) = std::env::var("SystemDrive") else {
            return;
        };
        let letter = drive.chars().next().unwrap();
        assert!(matches!(unmount(letter), Err(UnmountError::NotSubst)));
        assert!(!is_letter_free(letter), "システムドライブは触られていない");
        assert!(subst_target(letter).is_none());
    }

    /// subst 上のフォルダーを張ると、連鎖を実体まで解いて張る（PR#2457 レビュー P2）。
    /// `E:` → 実体、`M:` → `E:\sub` の形で `E:` を外しても `M:` が生き残ること。
    /// 解かずに張ると `M:` は `E:` に依存し、`E:` を外した瞬間に `M:\` が開けなくなる。
    #[test]
    fn mount_resolves_a_subst_chain_to_the_real_folder() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub").join("f.txt"), b"x").unwrap();
        let Some(outer) = Mounted::new(dir.path()) else {
            eprintln!("空きドライブレターが無いため測れない");
            return;
        };
        let Some(inner) = Mounted::new(Path::new(&format!(r"{}:\sub", outer.0))) else {
            eprintln!("空きドライブレターが無いため測れない");
            return;
        };
        let target = subst_target(inner.0).expect("subst として読める");
        assert_eq!(
            target.as_os_str().to_ascii_lowercase(),
            dir.path().join("sub").as_os_str().to_ascii_lowercase(),
            "外側の文字ではなく実体へ張る"
        );
        unmount(outer.0).unwrap();
        assert!(
            Path::new(&format!(r"{}:\f.txt", inner.0)).exists(),
            "外側を外しても内側は開ける"
        );
    }

    #[test]
    fn mount_long_target() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let mut long = PathBuf::from(format!(r"\\?\{}", dir.path().display()));
        for _ in 0..6 {
            long.push("a".repeat(50));
        }
        std::fs::create_dir_all(&long).unwrap();
        std::fs::write(long.join("f.txt"), b"x").unwrap();
        assert!(long.as_os_str().len() > 260);
        let Some(m) = Mounted::new(&long) else {
            eprintln!("空きドライブレターが無いため測れない");
            return;
        };
        let names: Vec<_> = std::fs::read_dir(format!(r"{}:\", m.0))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("f.txt")]);
    }
}
