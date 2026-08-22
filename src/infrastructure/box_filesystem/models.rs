use crate::domain::file_system::{FileItem, FileType};
use serde::Deserialize;
use std::path::PathBuf;
use std::time::SystemTime;

/// Box のルートフォルダー ID。
pub const ROOT_ID: &str = "0";

/// Box のフォルダー種別を表す `type` フィールド値。
pub const FOLDER_TYPE: &str = "folder";

/// `GET /folders/{id}/items` や `GET /files|folders/{id}` で返される Box アイテムリソース。
#[derive(Deserialize, Debug, Clone)]
pub struct BoxEntry {
    /// `"file"` / `"folder"` / `"web_link"`
    #[serde(rename = "type", default)]
    pub entry_type: String,
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// バイト数。フォルダーや一部の種別では省略され得るため既定 0。
    #[serde(default)]
    pub size: u64,
    /// RFC 3339（タイムゾーンオフセット付き）。
    #[serde(default)]
    pub modified_at: Option<String>,
    /// 作成日時（#1748）。RFC 3339（タイムゾーンオフセット付き）。`fields=` に `created_at` を
    /// 含めて要求したときだけ返る。
    ///
    /// **`content_created_at` ではない。** あちらはアップロード時にクライアントが申告した
    /// 「元ファイルの作成日時」で、申告が無ければ `null` になる。読み側が更新日時に
    /// `modified_at`（＝Box 側の時刻）を使っているのと揃えて、こちらも Box 側の時刻を採る。
    #[serde(default)]
    pub created_at: Option<String>,
    /// ルートからこの項目の親までの祖先チェーン。`fields=path_collection` を要求したときだけ入る。
    ///
    /// 検索結果の所在（#1301 の「場所」列）と、単一セグメントのパスへの祖先補完
    /// （`resolve_virtual_path`, #1778）が使う。**直接の親 1 段（`parent`）は持たない**——
    /// 補完はルートまで揃って初めて所在に使えるので、1 段だけ返るフィールドは
    /// 「途中から始まる絶対パス」を作る材料にしかならなかった。
    #[serde(default)]
    pub path_collection: Option<BoxPathCollection>,
}

/// `path_collection`。`entries` はルートから順に並ぶ（末尾が直接の親）。
#[derive(Deserialize, Debug, Clone)]
pub struct BoxPathCollection {
    #[serde(default)]
    pub entries: Vec<BoxParent>,
}

/// Box アイテムの親フォルダー参照。
#[derive(Deserialize, Debug, Clone)]
pub struct BoxParent {
    pub id: String,
    #[serde(default)]
    pub name: String,
}

/// `GET /folders/{id}/items` のレスポンス（offset/limit ページネーション）。
#[derive(Deserialize, Debug)]
pub struct BoxFolderItems {
    #[serde(default)]
    pub entries: Vec<BoxEntry>,
    #[serde(default)]
    pub total_count: u64,
    #[serde(default)]
    pub offset: u64,
    #[serde(default)]
    pub limit: u64,
}

/// `GET /2.0/search` のレスポンス（#1301）。形は `/folders/{id}/items` と同じ
/// offset/limit ページネーションだが、`entries` に任意の深さの項目が並ぶ。
#[derive(Deserialize, Debug)]
pub struct BoxSearchResults {
    #[serde(default)]
    pub entries: Vec<BoxEntry>,
    #[serde(default)]
    pub total_count: u64,
    #[serde(default)]
    pub offset: u64,
}

/// simple upload（`POST /files/content` ／ `/files/{id}/content`）のレスポンス。
/// 作成・更新されたファイルが `entries` に 1 件返る。
#[derive(Deserialize, Debug)]
pub struct BoxUploadResult {
    #[serde(default)]
    pub entries: Vec<BoxEntry>,
}

/// `POST /files/{id}/upload_sessions` のレスポンス（chunked upload セッション）。
#[derive(Deserialize, Debug)]
pub struct BoxUploadSession {
    /// セッション ID。
    pub id: String,
    /// 1 パートあたりのバイト数（最終パートを除き厳守する必要がある）。
    pub part_size: u64,
    /// Box が割り当てたパート PUT / commit の実 URL。
    /// リージョン等により upload ホストが変わり得るため、自前で組み立てず必ずこれを使う。
    pub session_endpoints: BoxUploadSessionEndpoints,
}

/// upload session のパート PUT / commit エンドポイント URL。
#[derive(Deserialize, Debug)]
pub struct BoxUploadSessionEndpoints {
    pub upload_part: String,
    pub commit: String,
}

/// Box が返す RFC 3339 の日時を [`SystemTime`] へ変換する。
///
/// 更新日時と作成日時で**同じ 1 つの関数**を通す。片方だけ別の書き方をすると、綴りを
/// 取り違えても値の形が同じで気付けない（#1748）。
fn parse_box_time(text: Option<&str>) -> Option<SystemTime> {
    let dt = chrono::DateTime::parse_from_rfc3339(text?).ok()?;
    Some(
        SystemTime::UNIX_EPOCH
            + std::time::Duration::new(dt.timestamp().max(0) as u64, dt.timestamp_subsec_nanos()),
    )
}

impl BoxEntry {
    pub fn is_folder(&self) -> bool {
        self.entry_type == FOLDER_TYPE
    }

    pub fn to_file_item(&self) -> FileItem {
        let file_type = if self.is_folder() {
            FileType::Directory
        } else {
            FileType::File
        };
        let last_modified = parse_box_time(self.modified_at.as_deref());
        let created = parse_box_time(self.created_at.as_deref());
        FileItem {
            name: self.name.clone(),
            path: PathBuf::from(format!("box://{}", self.id)),
            file_type,
            size: self.size,
            last_modified,
            created,
            attributes: 0,
            // 所在（#1303）は再帰列挙する側だけが知る。通常の一覧では常に None。
            relative_dir: None,
        }
    }
}
