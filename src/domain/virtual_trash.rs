//! 仮想ごみ箱（#1434）の土台。
//!
//! ごみ箱の無い保存先（SFTP / FTP / WebDAV / S3、ローカルの UNC・ネットワークドライブ・
//! リムーバブル）での通常削除を、ローカルの退避フォルダー
//! `<exe の隣>\virtual-trash\<YYYYMMDD-HHMMSS-xxxxxxxx>\<グループ番号>\<名前>` への移動に置き換える。
//! ここは削除ジョブが使う**方針・エントリ名・マニフェスト**だけを持ち、移動そのものは持たない。
//!
//! エントリ名は削除時刻（UTC）を含むので、保持期限の判定は名前だけでできる。**読めない名前は
//! 期限切れにしない**——退避フォルダーに利用者が置いた物を掃除で消さないため。

use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::FileSystem;
use crate::domain::virtual_path::VirtualPath;
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

/// エントリフォルダー直下に置くマニフェストのファイル名。
pub const MANIFEST_FILE: &str = "manifest.toml";

/// エントリ名の時刻部の書式（`YYYYMMDD-HHMMSS`）。
const TIME_FORMAT: &str = "%Y%m%d-%H%M%S";
/// エントリ名の長さ（`YYYYMMDD-HHMMSS` 15 + `-` 1 + nonce 8）。
const ENTRY_NAME_LEN: usize = 24;

/// 仮想ごみ箱の方針。削除ジョブへ運ぶ。
#[derive(Clone)]
pub struct VirtualTrashPolicy {
    /// 退避フォルダーのルート（`virtual-trash`）。
    pub root: PathBuf,
    /// 退避先（ローカル）を操作する FS。
    pub local_fs: Arc<dyn FileSystem>,
    /// 保持日数。`0` は期限切れ掃除をしない。
    pub retention_days: u32,
    /// 退避前の合計サイズの上限（バイト）。超えたら何も消さずエラー。
    pub max_bytes: u64,
    /// 退避（移動）で出所を消す前に内容を照合するか。
    pub verify: bool,
}

impl VirtualTrashPolicy {
    /// 設定から方針を組む。保持日数が `0`（無効）なら `None`——削除は従来どおり。
    ///
    /// 照合（`verify`）は**移動の照合の設定**（`verify_after_move`, #2621）に従う。退避は
    /// 「出所を消す前に宛先へ運ぶ」移動そのもので、壊れた写しを残して出所を消す危険も同じだから。
    pub fn from_config(
        config: &crate::domain::config::AppConfig,
        root: PathBuf,
        local_fs: Arc<dyn FileSystem>,
    ) -> Option<Self> {
        let retention_days = config.virtual_trash_days();
        (retention_days > 0).then(|| Self {
            root,
            local_fs,
            retention_days,
            max_bytes: config.virtual_trash_max_bytes(),
            verify: config.verify_after_move(),
        })
    }
}

impl VirtualTrashPolicy {
    /// 退避した削除の**やり直し**（`Y`）の方針。設定が有効ならそれ（[`from_config`](Self::from_config)）、
    /// 無効（保持 `0`）でも退避は行い、期限切れの掃除だけをしない（`retention_days = 0`）。
    ///
    /// やり直しの時点の設定へ素直に従うと、`Z` のあとで仮想ごみ箱を切った利用者の `Y` が
    /// **確認なしの恒久削除**になる——元の操作は「戻せる削除」だったのに、やり直しだけが
    /// 戻せない操作に化ける。上限（`max_bytes`）は設定どおりで、超えれば何も消さずに止まる。
    pub fn for_redo(
        config: &crate::domain::config::AppConfig,
        root: PathBuf,
        local_fs: Arc<dyn FileSystem>,
    ) -> Self {
        Self::from_config(config, root.clone(), local_fs.clone()).unwrap_or_else(|| Self {
            root,
            local_fs,
            retention_days: 0,
            max_bytes: config.virtual_trash_max_bytes(),
            verify: config.verify_after_move(),
        })
    }
}

impl std::fmt::Debug for VirtualTrashPolicy {
    /// `local_fs` は trait オブジェクトで `Debug` を持たないため除く。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VirtualTrashPolicy")
            .field("root", &self.root)
            .field("retention_days", &self.retention_days)
            .field("max_bytes", &self.max_bytes)
            .field("verify", &self.verify)
            .finish_non_exhaustive()
    }
}

/// エントリフォルダー名を作る。UTC の `YYYYMMDD-HHMMSS-` に `nonce` の 8 桁小文字 16 進が続く。
pub fn entry_name(now: SystemTime, nonce: u32) -> String {
    let t: DateTime<Utc> = now.into();
    format!("{}-{nonce:08x}", t.format(TIME_FORMAT))
}

/// [`entry_name`] が作る形の名前から削除時刻（秒精度）を読む。それ以外の名前は `None`。
pub fn parse_entry_time(name: &str) -> Option<SystemTime> {
    if name.len() != ENTRY_NAME_LEN || !name.is_ascii() {
        return None;
    }
    let (time_part, rest) = name.split_at(15);
    let nonce = rest.strip_prefix('-')?;
    if !nonce
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let naive = NaiveDateTime::parse_from_str(time_part, TIME_FORMAT).ok()?;
    Some(naive.and_utc().into())
}

/// エントリが保持期限を過ぎたか。`now - 削除時刻 >= retention_days 日` で真。
///
/// **読めない名前は偽**（利用者が置いた物を掃除で消さない）。`retention_days == 0` は常に偽。
pub fn is_expired(name: &str, now: SystemTime, retention_days: u32) -> bool {
    if retention_days == 0 {
        return false;
    }
    let Some(t) = parse_entry_time(name) else {
        return false;
    };
    let limit = std::time::Duration::from_secs(u64::from(retention_days) * 24 * 60 * 60);
    // 時計が戻って `t` が未来になった場合は経過なし（期限切れにしない）。
    now.duration_since(t).is_ok_and(|age| age >= limit)
}

/// `path` が `root` の配下（`root` 自身を含む）か。大小を無視し、`/` と `\` を同一視して
/// コンポーネント境界で比べる（`C:\a\trashx` は `C:\a\trash` の配下ではない）。
pub fn is_under_root(path: &Path, root: &Path) -> bool {
    fn normalize(p: &Path) -> String {
        p.to_string_lossy()
            .replace('/', "\\")
            .to_lowercase()
            .trim_end_matches('\\')
            .to_string()
    }
    let root = normalize(root);
    if root.is_empty() {
        return false;
    }
    let path = normalize(path);
    path == root
        || path
            .strip_prefix(&root)
            .is_some_and(|rest| rest.starts_with('\\'))
}

/// エントリフォルダーに書くマニフェスト。復元と一覧の手がかり。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// 削除した時刻（RFC 3339・UTC）。
    pub deleted_at: String,
    /// 元の場所（親フォルダー）の表示文字列。
    pub source: String,
    pub items: Vec<ManifestItem>,
}

/// マニフェストの 1 項目。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ManifestItem {
    /// 退避先のグループ番号フォルダー。
    pub group: u32,
    /// 元のパス（表示文字列）。
    pub original: String,
    /// グループ内での名前。
    pub name: String,
    /// 項目の正規ロケーション（`VirtualPath::to_canonical_url()`。#2714）。再起動後に元の FS
    /// （接続先）を引き当てる。持たない FS・旧形式では `None`（[`restore_target`] が補う）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// 出所の削除が途中で止まったフォルダーか（#2714）。配下の一部は消えていて、退避先が
    /// 消えた子の唯一のコピーである。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

/// 項目を戻す先（#2714）。`location` があればその場所。無ければ `original` がドライブ付き絶対
/// パス（`C:\…`）か UNC（`\\server\share\…`）のときだけ物理パス。それ以外（`/home/a` など
/// 接続型 FS の境界パスや相対パス）は `None`——別の FS の同じ綴りへ戻さないため。
pub fn restore_target(item: &ManifestItem) -> Option<VirtualPath> {
    if let Some(location) = &item.location {
        return Some(VirtualPath::from_string(location));
    }
    let original = item.original.as_str();
    let bytes = original.as_bytes();
    let drive_absolute = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let unc = original.starts_with(r"\\") && original.len() > 2;
    (drive_absolute || unc).then(|| VirtualPath::Physical(PathBuf::from(original)))
}

impl Manifest {
    pub fn to_toml(&self) -> Result<String, AppError> {
        toml::to_string(self).map_err(|e| AppError::InternalError(ErrorDetail::Raw(e.to_string())))
    }

    pub fn from_toml(s: &str) -> Result<Self, AppError> {
        toml::from_str(s).map_err(|e| AppError::InternalError(ErrorDetail::Raw(e.to_string())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    /// 2026-10-18 12:34:56 UTC。
    const T: u64 = 1_792_326_896;

    /// やり直しの方針は、設定が無効でも退避を行い、掃除だけを止める。設定が有効ならその値。
    /// 無効のとき `None`（＝恒久削除へ倒れる）にすると落ちる。
    #[test]
    fn for_redo_keeps_trashing_even_when_disabled() {
        use crate::domain::config::{AppConfig, FileOperationsConfig};
        let local: Arc<dyn FileSystem> = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        let disabled = AppConfig {
            file_operations: Some(FileOperationsConfig {
                virtual_trash_days: Some(0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let p = VirtualTrashPolicy::for_redo(&disabled, PathBuf::from("C:\\vt"), local.clone());
        assert_eq!(p.retention_days, 0, "掃除はしない");
        assert_eq!(p.max_bytes, disabled.virtual_trash_max_bytes());
        let enabled = AppConfig::default();
        let p = VirtualTrashPolicy::for_redo(&enabled, PathBuf::from("C:\\vt"), local);
        assert_eq!(p.retention_days, 7);
    }

    /// 名前に埋めた時刻を秒単位で読み戻せること。書式と解析がずれると落ちる。
    #[test]
    fn entry_name_roundtrips_time() {
        let name = entry_name(at(T), 0xdead_beef);
        assert_eq!(name, "20261018-123456-deadbeef");
        assert_eq!(parse_entry_time(&name), Some(at(T)));
        // 小数秒は切り捨てられる。
        let frac = SystemTime::UNIX_EPOCH + Duration::from_millis(T * 1000 + 999);
        assert_eq!(parse_entry_time(&entry_name(frac, 1)), Some(at(T)));
        assert!(entry_name(at(T), 5).ends_with("-00000005"));
    }

    /// 自分の形以外の名前は時刻として読まない。
    #[test]
    fn parse_rejects_foreign_names() {
        for bad in [
            "foo",
            "",
            "20261301-000000-00000000",
            "20261018-123456",
            "20261018-123456-DEADBEEF",
            "20261018-123456-deadbee",
            "20261018-123456-deadbeeff",
            "20261018_123456-deadbeef",
            "20261018-123456-deadbeeg",
            "２０２６1018-123456-deadbeef",
        ] {
            assert_eq!(parse_entry_time(bad), None, "{bad:?}");
        }
    }

    /// 期限切れの選別。境界（ちょうど N 日）は含み、読めない名前と保持 0 は選ばない。
    #[test]
    fn expired_entries_are_selected_only_past_retention() {
        let name = entry_name(at(T), 1);
        let day = 24 * 60 * 60;
        assert!(!is_expired(&name, at(T + 7 * day - 1), 7), "期限前");
        assert!(is_expired(&name, at(T + 7 * day), 7), "ちょうど期限");
        assert!(is_expired(&name, at(T + 8 * day), 7), "期限後");
        assert!(
            !is_expired("my-notes", at(T + 100 * day), 7),
            "読めない名前"
        );
        assert!(!is_expired(&name, at(T + 100 * day), 0), "保持 0 は無効");
        assert!(!is_expired(&name, at(T - 10), 7), "時計が戻った");
    }

    /// 接頭辞判定は大小・区切りの違いを吸収し、コンポーネント境界で切る。
    #[test]
    fn is_under_root_respects_component_boundary_and_case() {
        let root = Path::new(r"C:\a\trash");
        assert!(is_under_root(Path::new(r"C:\a\trash"), root));
        assert!(is_under_root(Path::new(r"C:\a\trash\e\1\x.txt"), root));
        assert!(is_under_root(Path::new(r"c:/A/TRASH/e/x"), root));
        assert!(is_under_root(
            Path::new(r"C:\a\trash\e"),
            Path::new(r"C:\a\trash\")
        ));
        assert!(!is_under_root(Path::new(r"C:\a\trashx"), root));
        assert!(!is_under_root(Path::new(r"C:\a\trashx\e"), root));
        assert!(!is_under_root(Path::new(r"C:\a"), root));
        assert!(!is_under_root(Path::new(r"C:\a\x"), Path::new("")));
    }

    #[test]
    fn manifest_roundtrips_toml() {
        let m = Manifest {
            deleted_at: "2026-10-18T12:34:56Z".into(),
            source: r"sftp://host/dir".into(),
            items: vec![
                ManifestItem {
                    group: 0,
                    original: r"C:\dir\a.txt".into(),
                    name: "a.txt".into(),
                    location: None,
                    partial: false,
                },
                ManifestItem {
                    group: 1,
                    original: "日本語 \"q\".txt".into(),
                    name: "日本語 \"q\".txt".into(),
                    location: None,
                    partial: false,
                },
            ],
        };
        let text = m.to_toml().unwrap();
        assert_eq!(Manifest::from_toml(&text).unwrap(), m);
        assert!(Manifest::from_toml("not = [valid").is_err());
    }

    /// 新しい 2 欄（`location` / `partial`）の書き出しと読み込みがずれると落ちる。
    #[test]
    fn manifest_roundtrips_with_location_and_partial() {
        let m = Manifest {
            deleted_at: "2026-10-18T12:34:56Z".into(),
            source: String::new(),
            items: vec![
                ManifestItem {
                    group: 0,
                    original: "/home/alice/dir".into(),
                    name: "dir".into(),
                    location: Some("sftp://alice@h:22/home/alice/dir".into()),
                    partial: true,
                },
                ManifestItem {
                    group: 0,
                    original: "/home/alice/b.txt".into(),
                    name: "b.txt".into(),
                    location: Some("sftp://alice@h:22/home/alice/b.txt".into()),
                    partial: false,
                },
            ],
        };
        let text = m.to_toml().unwrap();
        assert!(text.contains("partial = true"));
        // false は書かない（旧形式と同じ見た目を保つ）。
        assert_eq!(text.matches("partial").count(), 1);
        assert_eq!(Manifest::from_toml(&text).unwrap(), m);
    }

    /// `location` / `partial` 行の無い旧形式を読めないと落ちる。
    #[test]
    fn manifest_without_new_fields_still_parses() {
        let old = r#"
deleted_at = "2026-10-18T12:34:56Z"
source = ""

[[items]]
group = 0
original = 'C:\dir\a.txt'
name = "a.txt"
"#;
        let m = Manifest::from_toml(old).unwrap();
        assert_eq!(m.items.len(), 1);
        assert_eq!(m.items[0].location, None);
        assert!(!m.items[0].partial);
    }

    fn item(original: &str, location: Option<&str>) -> ManifestItem {
        ManifestItem {
            group: 0,
            original: original.into(),
            name: "a.txt".into(),
            location: location.map(str::to_string),
            partial: false,
        }
    }

    /// location 有りはその場所（往復）、無しは絶対ローカルパスだけ物理パス、接続型の境界パスや
    /// 相対は `None`（別 FS の同じ綴りへ戻さない）。
    #[test]
    fn restore_target_falls_back_only_for_absolute_local_paths() {
        let url = "sftp://alice@h:22/home/a.txt";
        let vp = VirtualPath::Sftp {
            host: "h".into(),
            port: 22,
            user: "alice".into(),
            path: "/home/a.txt".into(),
        };
        assert_eq!(vp.to_canonical_url(), url);
        assert_eq!(restore_target(&item("/home/a.txt", Some(url))), Some(vp));
        assert_eq!(
            restore_target(&item(r"C:\x\a.txt", None)),
            Some(VirtualPath::Physical(PathBuf::from(r"C:\x\a.txt")))
        );
        assert_eq!(
            restore_target(&item(r"\\srv\share\a.txt", None)),
            Some(VirtualPath::Physical(PathBuf::from(r"\\srv\share\a.txt")))
        );
        assert_eq!(restore_target(&item("/home/a.txt", None)), None);
        assert_eq!(restore_target(&item("a.txt", None)), None);
        assert_eq!(restore_target(&item(r"dir\a.txt", None)), None);
    }
}
