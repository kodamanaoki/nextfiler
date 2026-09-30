//! 差分ツールへ渡すために取得したリモートのファイルの置き場所（#1382）。
//!
//! # 置き場所
//!
//! `%TEMP%\nextfiler-diff\<pid>-<時刻>-<連番>\{left,right}\<表示名>`。
//!
//! - 1 回の比較ごとに 1 つのディレクトリ（セッション）を作る。前の比較のファイルを差分ツールが
//!   まだ開いているかもしれないので、使い回さない。
//! - 左右を別のサブディレクトリに分ける。`a\readme.txt` と `b\readme.txt` の比較は名前が同じで、
//!   同じ場所へ書くと片方が消える。
//! - ファイル名は**表示名を保つ**（差分ツールの見出しと、拡張子による構文強調のため）。
//!   ただし表示名は仮想 FS 由来なので、そのままパスへ連結しない（[`sanitize_file_name`]）。
//!
//! # 後始末
//!
//! 差分ツールがいつ閉じられたかは分からない（WinMerge は既存のプロセスへ引き渡して即座に終わる
//! ことがある）。そのため比較の直後には消さず、**起動時に 24 時間より古いセッションを消す**
//! （[`sweep_stale`]）。取得に失敗・キャンセルしたセッションは、その場で消す（差分ツールへは
//! 渡っていない）。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// `%TEMP%` の下に作る置き場所の名前。
const ROOT_NAME: &str = "nextfiler-diff";

/// これより古いセッションは起動時に消す。
pub const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// 1 つのファイル名に許す長さ（UTF-16 ではなく `char` 数の目安）。`MAX_PATH` の手前に収め、
/// 一時ディレクトリ側の長さを足しても差分ツールが開けるようにする。
const MAX_NAME_CHARS: usize = 120;

/// 比較の左右。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffSlot {
    Left,
    Right,
}

impl DiffSlot {
    fn dir_name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

/// 置き場所の根（`%TEMP%\nextfiler-diff`）。
pub fn root() -> PathBuf {
    std::env::temp_dir().join(ROOT_NAME)
}

/// 新しいセッションのディレクトリのパスを決める（作成はしない）。
///
/// 同じプロセスの同じ時刻でも重ならないよう連番を足す。
pub fn new_session_dir(root: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    root.join(format!("{}-{stamp}-{seq}", std::process::id()))
}

/// セッション内で `slot` 側のファイルを置くパス。
pub fn slot_path(session: &Path, slot: DiffSlot, display_name: &str) -> PathBuf {
    session
        .join(slot.dir_name())
        .join(sanitize_file_name(display_name))
}

/// 仮想 FS 由来の表示名を、1 つのファイル名として安全な形にする。
///
/// - 区切り文字（`\` `/`）の前は捨て、最後の成分だけを使う（`..\..\x` で置き場所の外へ
///   出られないように）。
/// - Windows のファイル名に使えない文字と制御文字は `_` に置き換える。
/// - 末尾のピリオドと空白は落とす（Win32 が黙って削り、別名になる）。
/// - 空・`.`・`..` は `file` にする。
/// - 予約デバイス名（`CON` `NUL` `COM1` など。拡張子付きも同じ）は先頭に `_` を付ける。
/// - 長すぎる名前は拡張子を残して詰める。
pub fn sanitize_file_name(display_name: &str) -> String {
    let last = display_name
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(display_name);
    let replaced: String = last
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = replaced.trim_end_matches(['.', ' ']);
    let mut name = if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "file".to_string()
    } else {
        trimmed.to_string()
    };
    if is_reserved_device_name(&name) {
        name.insert(0, '_');
    }
    shorten(&name)
}

fn is_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.len() == 4
            && upper.as_bytes()[3].is_ascii_digit()
            && upper.as_bytes()[3] != b'0')
}

/// 長すぎる名前を、拡張子（最後の `.` 以降。短いものに限る）を残して詰める。
fn shorten(name: &str) -> String {
    if name.chars().count() <= MAX_NAME_CHARS {
        return name.to_string();
    }
    let ext = name
        .rfind('.')
        .map(|i| &name[i..])
        .filter(|ext| ext.chars().count() <= 16)
        .unwrap_or("");
    let keep = MAX_NAME_CHARS - ext.chars().count();
    let stem: String = name.chars().take(keep).collect();
    format!("{stem}{ext}")
}

/// 取得を終えたファイルを読み取り専用にする。
///
/// 一時ファイルを差分ツールで編集して保存しても、元のファイルへは戻らない。書き込めないように
/// しておけば、ツール側が「読み取り専用」と表示するので、編集した内容が黙って捨てられない。
pub fn mark_read_only(path: &Path) -> io::Result<()> {
    let mut permissions = std::fs::metadata(path)?.permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(path, permissions)
}

/// セッションのディレクトリを中身ごと消す。読み取り専用のファイルも消す。
///
/// Windows の `remove_dir_all` は読み取り専用のファイルで失敗することがあるので、
/// 先に属性を外してから消す。
pub fn remove_session(session: &Path) -> io::Result<()> {
    clear_read_only(session);
    std::fs::remove_dir_all(session)
}

fn clear_read_only(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            clear_read_only(&path);
        } else if let Ok(metadata) = entry.metadata() {
            let mut permissions = metadata.permissions();
            if permissions.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                permissions.set_readonly(false);
                let _ = std::fs::set_permissions(&path, permissions);
            }
        }
    }
}

/// `root` の下で、更新日時が `now - max_age` より古いセッションを消す。消した数を返す。
///
/// 起動時に 1 回呼ぶ。消せなかったもの（差分ツールがまだ開いている等）は次の起動で再び試す。
pub fn sweep_stale(root: &Path, now: SystemTime, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        let is_stale = now.duration_since(modified).is_ok_and(|age| age >= max_age);
        if !is_stale {
            continue;
        }
        match remove_session(&path) {
            Ok(()) => removed += 1,
            Err(e) => log::info!("差分ツールの一時ファイルを消せない（次回再試行）: {path:?}: {e}"),
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_keeps_ordinary_names() {
        assert_eq!(sanitize_file_name("readme.txt"), "readme.txt");
        assert_eq!(
            sanitize_file_name("日本語 ファイル.md"),
            "日本語 ファイル.md"
        );
    }

    /// 表示名に区切りが混ざっても置き場所の外へ出ない。
    #[test]
    fn sanitize_drops_path_components() {
        assert_eq!(sanitize_file_name(r"..\..\evil.txt"), "evil.txt");
        assert_eq!(sanitize_file_name("a/b/c.txt"), "c.txt");
        assert_eq!(sanitize_file_name(".."), "file");
        assert_eq!(sanitize_file_name(r"dir\"), "file");
        assert_eq!(sanitize_file_name(""), "file");
    }

    #[test]
    fn sanitize_replaces_invalid_chars_and_trailing_dots() {
        assert_eq!(sanitize_file_name("a:b*c?.txt"), "a_b_c_.txt");
        assert_eq!(sanitize_file_name("tab\there"), "tab_here");
        assert_eq!(sanitize_file_name("name. . "), "name");
    }

    #[test]
    fn sanitize_escapes_reserved_device_names() {
        assert_eq!(sanitize_file_name("CON"), "_CON");
        assert_eq!(sanitize_file_name("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_file_name("com1.log"), "_com1.log");
        assert_eq!(sanitize_file_name("COM0.log"), "COM0.log");
        assert_eq!(sanitize_file_name("console.txt"), "console.txt");
    }

    #[test]
    fn sanitize_shortens_long_names_keeping_extension() {
        let long = format!("{}.txt", "a".repeat(300));
        let short = sanitize_file_name(&long);
        assert_eq!(short.chars().count(), MAX_NAME_CHARS);
        assert!(short.ends_with(".txt"));
    }

    /// 左右で同じ名前でも同じ場所にならない。
    #[test]
    fn left_right_same_name_do_not_collide() {
        let session = Path::new(r"C:\t\s");
        let left = slot_path(session, DiffSlot::Left, "readme.txt");
        let right = slot_path(session, DiffSlot::Right, "readme.txt");
        assert_ne!(left, right);
        assert!(left.starts_with(session) && right.starts_with(session));
    }

    #[test]
    fn session_dirs_are_unique() {
        let root = Path::new(r"C:\t");
        assert_ne!(new_session_dir(root), new_session_dir(root));
    }

    /// 読み取り専用にしたファイルもセッションごと消せる。
    #[test]
    fn remove_session_removes_read_only_files() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("s");
        let file = slot_path(&session, DiffSlot::Left, "a.txt");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"x").unwrap();
        mark_read_only(&file).unwrap();
        assert!(std::fs::metadata(&file).unwrap().permissions().readonly());

        remove_session(&session).unwrap();
        assert!(!session.exists());
    }

    #[test]
    fn sweep_stale_removes_old_keeps_recent() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let session = root.join("s1");
        let file = slot_path(&session, DiffSlot::Right, "a.txt");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"x").unwrap();
        mark_read_only(&file).unwrap();
        // 置き場所の直下にあるファイルはセッションではないので触らない。
        std::fs::write(root.join("stray.txt"), b"y").unwrap();

        // 作ったばかりなので「今」から見れば新しい。
        assert_eq!(sweep_stale(root, SystemTime::now(), STALE_AFTER), 0);
        assert!(session.exists());

        // 25 時間後から見れば古い。
        let later = SystemTime::now() + Duration::from_secs(25 * 60 * 60);
        assert_eq!(sweep_stale(root, later, STALE_AFTER), 1);
        assert!(!session.exists());
        assert!(root.join("stray.txt").exists());
    }

    #[test]
    fn sweep_stale_without_root_is_noop() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(
            sweep_stale(&temp.path().join("absent"), SystemTime::now(), STALE_AFTER),
            0
        );
    }
}
