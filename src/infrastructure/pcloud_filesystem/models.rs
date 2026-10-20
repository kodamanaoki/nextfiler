use crate::domain::file_system::{FileItem, FileType};
use serde::{Deserialize, Deserializer};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// pCloud のルートフォルダー ID（種別の接頭辞込み。`folderid=0`）。
pub const ROOT_ID: &str = "d0";
/// アプリ側で出すルートの表示名。pCloud が返すルートの名前は `"/"` なので揃える。
pub const ROOT_DISPLAY_NAME: &str = "pCloud";
/// `FileItem.path` のスキーム接頭辞。
pub const SCHEME: &str = "pcloud://";

/// id の種別。接頭辞（`d` / `f`）から決まる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdKind {
    Folder,
    File,
}

/// 受け取ったパスから pCloud の id（`d123` / `f456`）を取り出す。
///
/// 一覧アイテムの `FileItem.path` は `pcloud://{id}` 形式なので、スキームを剥がす。
/// ナビゲーション経由（`VirtualPath::to_fs_path()`）の裸 id はそのまま返す（no-op）。
pub fn extract_id(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix(SCHEME).unwrap_or(&s).to_string()
}

/// `d123` / `f456` を種別と数値 id へ分解する。接頭辞が無い・数値でない id は `None`。
pub fn parse_id(id: &str) -> Option<(IdKind, u64)> {
    let kind = match id.as_bytes().first()? {
        b'd' => IdKind::Folder,
        b'f' => IdKind::File,
        _ => return None,
    };
    let number = id[1..].parse::<u64>().ok()?;
    Some((kind, number))
}

/// 種別と数値 id から `d123` / `f456` を組む。
pub fn format_id(kind: IdKind, number: u64) -> String {
    match kind {
        IdKind::Folder => format!("d{number}"),
        IdKind::File => format!("f{number}"),
    }
}

/// id から `pcloud://{id}` を組む。
pub fn item_path(id: &str) -> PathBuf {
    PathBuf::from(format!("{SCHEME}{id}"))
}

/// 数値でなければ読み捨てて `None` にする。`timeformat=timestamp` を要求しているので通常は
/// 整数だが、想定外の綴りで一覧全体の解析を落とさない。
fn lenient_i64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    let v = Option::<serde_json::Value>::deserialize(d)?;
    Ok(v.and_then(|v| v.as_i64()))
}

/// `listfolder` / `stat` が返す 1 件分のメタデータ。
#[derive(Deserialize, Debug, Clone)]
pub struct PCloudEntry {
    /// `"d123"` / `"f456"`。
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub isfolder: bool,
    #[serde(default)]
    pub folderid: Option<u64>,
    #[serde(default)]
    pub fileid: Option<u64>,
    /// ルートは持たない。
    #[serde(default)]
    pub parentfolderid: Option<u64>,
    /// バイト数。フォルダーは持たない。
    #[serde(default)]
    pub size: Option<u64>,
    /// 更新日時（Unix 秒。`timeformat=timestamp`）。
    #[serde(default, deserialize_with = "lenient_i64")]
    pub modified: Option<i64>,
    /// 作成日時（Unix 秒）。
    #[serde(default, deserialize_with = "lenient_i64")]
    pub created: Option<i64>,
    /// `listfolder` のときだけ入る子の一覧（**ページング無し・全件一括**）。
    #[serde(default)]
    pub contents: Option<Vec<PCloudEntry>>,
}

/// `listfolder` / `stat` の応答（`result == 0` のとき）。
#[derive(Deserialize, Debug)]
pub struct MetadataResponse {
    pub metadata: PCloudEntry,
}

/// `uploadfile` の応答（`result == 0` のとき）。`metadata` は**配列**（実測）。
#[derive(Deserialize, Debug)]
pub struct UploadResponse {
    #[serde(default)]
    pub metadata: Vec<PCloudEntry>,
}

/// `getfilelink` の応答。`https://{hosts[0]}{path}` を**認証ヘッダー無しで** GET する。
#[derive(Deserialize, Debug)]
pub struct FileLink {
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub path: String,
}

fn to_system_time(secs: Option<i64>) -> Option<SystemTime> {
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs?.max(0) as u64))
}

impl PCloudEntry {
    /// この項目の id（接頭辞込み）。`folderid` / `fileid` から組み、無ければ `id` フィールド。
    pub fn item_id(&self) -> String {
        match (self.isfolder, self.folderid, self.fileid) {
            (true, Some(n), _) => format_id(IdKind::Folder, n),
            (false, _, Some(n)) => format_id(IdKind::File, n),
            _ => self.id.clone(),
        }
    }

    pub fn to_file_item(&self) -> FileItem {
        let id = self.item_id();
        let file_type = if self.isfolder {
            FileType::Directory
        } else {
            FileType::File
        };
        FileItem {
            name: self.name.clone(),
            path: item_path(&id),
            file_type,
            size: if self.isfolder {
                0
            } else {
                self.size.unwrap_or(0)
            },
            last_modified: to_system_time(self.modified),
            created: to_system_time(self.created),
            attributes: 0,
            reparse_tag: 0,
            // 所在（#1303）は再帰列挙する側だけが知る。通常の一覧では常に None。
            relative_dir: None,
            subkind: None,
        }
    }
}
