use crate::domain::cloud_web_url::BoxItemKind;
use crate::domain::file_system::{FileItem, FileType, ItemSubkind};
use serde::Deserialize;
use std::path::PathBuf;
use std::time::SystemTime;

/// Box のルートフォルダー ID。
pub const ROOT_ID: &str = "0";

/// Box のフォルダー種別を表す `type` フィールド値。
pub const FOLDER_TYPE: &str = "folder";
/// Box のブックマーク種別を表す `type` フィールド値（#1858 / #1859）。
pub const WEB_LINK_TYPE: &str = "web_link";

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
    /// **サーバー側の最終更新時刻**。RFC 3339（タイムゾーンオフセット付き）。
    ///
    /// 更新日時としては読まない（#1847）。クライアントから指定できず、`PUT /files/{id}` を
    /// 撃つたびに——たとえ改名だけでも——現在時刻へ進む。読むのは
    /// [`content_modified_at`](Self::content_modified_at) で、こちらはそれが欠けている
    /// `web_link` のフォールバックとしてだけ使う。
    #[serde(default)]
    pub modified_at: Option<String>,
    /// **更新日時（#1847）**。RFC 3339（タイムゾーンオフセット付き）。`fields=` に
    /// `content_modified_at` を含めて要求したときだけ返る。
    ///
    /// Box Web UI が "Modified" として出しているのもこちらで（実測 2026-08-24: `modified_at` と
    /// 2 週間ずれた実ファイルで確認）、クライアントから `PUT` で指定でき、コピーでは元の値が
    /// 自動継承され、改名・移動でも保たれる。
    ///
    /// **`web_link`（Box のブックマーク）はこのフィールドを持たない**（実測 2026-08-24: 応答に
    /// 現れない）。一覧に混ざり [`to_file_item`](BoxEntry::to_file_item) は folder 以外を
    /// `File` として通すので、[`modified_at`](Self::modified_at) へのフォールバックは
    /// 到達する腕である——落とすと web_link の更新日時が空欄になる。
    #[serde(default)]
    pub content_modified_at: Option<String>,
    /// 作成日時（#1748）。RFC 3339（タイムゾーンオフセット付き）。`fields=` に `created_at` を
    /// 含めて要求したときだけ返る。
    ///
    /// **`content_created_at` ではない。** 更新日時を `content_modified_at` へ移した（#1847）
    /// 今も、作成日時はこちらのまま。理由が変わったので書き残す——**フォルダーでは
    /// `content_created_at` が `content_modified_at` に連動して動く**（実測 2026-08-24:
    /// `PUT /folders/{id}` に `content_modified_at` だけを送ると `content_created_at` も同じ値に
    /// なった）。作成日時の読み側もそちらへ移すと、「更新日時だけ変えられる」という
    /// [`TimestampSupport::ModifiedOnly`](crate::domain::file_system::TimestampSupport::ModifiedOnly)
    /// の宣言が、フォルダーに対して振る舞いと割れる。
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

    /// `FileType` の 2 値へ丸めると失われる細分種別（#1873）。応答の `type` が
    /// `web_link` かを読む唯一の場所。
    ///
    /// 未知の `type` は `None`。**[`to_file_item`](Self::to_file_item) の既定と揃える**ため
    /// ——あちらも folder 以外を `File` にするので、一覧に「ファイル」として並んでいる項目の
    /// URL がファイル URL になり、2 つの綴りが同じ既定で動く。
    /// （どの綴りが「まし」かでは決めない。実測 2026-08-26・#1859 では
    /// `/web_link/{file の id}` も `/file/{web_link の id}` も同じ 404 ページで、
    /// 外した綴り同士に差は無かった。）
    pub fn subkind(&self) -> Option<ItemSubkind> {
        (self.entry_type == WEB_LINK_TYPE).then_some(ItemSubkind::Bookmark)
    }

    /// Box Web の URL 経路を決める種別（#1859）。
    ///
    /// **[`to_file_item`](Self::to_file_item) が載せるのと同じ 2 つの材料から組む**（#1873）。
    /// 実行経路（`browser_url`）はここを、パスコピーは `FileItem` 側を通るが、写像は
    /// [`BoxItemKind::from_item`] 1 つなので**2 つの経路が別の綴りへ分かれることがない**。
    pub fn web_url_kind(&self) -> BoxItemKind {
        BoxItemKind::from_item(self.is_folder(), self.subkind())
    }

    pub fn to_file_item(&self) -> FileItem {
        let file_type = if self.is_folder() {
            FileType::Directory
        } else {
            FileType::File
        };
        // 更新日時は `content_modified_at`（#1847）。`web_link` はそれを持たないので
        // `modified_at` へ落ちる（フィールドの doc 参照）。
        let last_modified = parse_box_time(
            self.content_modified_at
                .as_deref()
                .or(self.modified_at.as_deref()),
        );
        let created = parse_box_time(self.created_at.as_deref());
        FileItem {
            name: self.name.clone(),
            path: PathBuf::from(format!("box://{}", self.id)),
            file_type,
            size: self.size,
            last_modified,
            created,
            attributes: 0,
            reparse_tag: 0,
            // 所在（#1303）は再帰列挙する側だけが知る。通常の一覧では常に None。
            relative_dir: None,
            // `file_type` が `File` へ丸める `web_link` を、種別として別に運ぶ（#1873）。
            // これが presentation まで届かないと、パスコピーが `/file/{id}` を出す。
            subkind: self.subkind(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(entry_type: &str) -> BoxEntry {
        serde_json::from_str(&format!(
            r#"{{"type":"{entry_type}","id":"7","name":"probe"}}"#
        ))
        .expect("BoxEntry should deserialize")
    }

    /// 実行経路（`web_url_kind`）とパスコピー（`FileItem::subkind`）が**同じ材料から組まれる**
    /// こと（#1873）。片方だけを直した #1859 の形に戻ると、この対応表のどこかが割れる。
    #[test]
    fn url_kind_and_subkind_agree_for_every_type() {
        for (entry_type, kind, subkind) in [
            ("file", BoxItemKind::File, None),
            ("folder", BoxItemKind::Folder, None),
            (
                WEB_LINK_TYPE,
                BoxItemKind::WebLink,
                Some(ItemSubkind::Bookmark),
            ),
        ] {
            let e = entry(entry_type);
            assert_eq!(e.web_url_kind(), kind, "{entry_type} の URL 経路");
            assert_eq!(e.subkind(), subkind, "{entry_type} の細分種別");
            assert_eq!(
                e.to_file_item().subkind,
                subkind,
                "{entry_type} は FileItem へも同じ値を載せるべき"
            );
        }
    }

    /// 未知の `type` は `to_file_item` の既定（folder 以外は `File`）と揃えて「ファイル」扱い。
    /// 細分種別も持たせない——`web_link` かどうか分からないものを `/web_link/` へ送ると、
    /// 実測で確かめた 404（#1859）をこちらから作りに行くことになる。
    #[test]
    fn an_unknown_type_stays_a_plain_file() {
        let e = entry("something-new");
        assert_eq!(e.subkind(), None);
        assert_eq!(e.web_url_kind(), BoxItemKind::File);
        assert_eq!(e.to_file_item().file_type, FileType::File);
    }
}
