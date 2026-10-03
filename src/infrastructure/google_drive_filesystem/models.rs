use crate::domain::file_system::{FileItem, FileType, ItemSubkind};
use crate::domain::google_export::GoogleNativeKind;
use serde::Deserialize;
use std::path::PathBuf;
use std::time::SystemTime;

pub const FOLDER_MIME: &str = "application/vnd.google-apps.folder";

/// Google Drive のルートフォルダー ID。
pub const ROOT_ID: &str = "root";

/// `files.list` / `files.get` で返される Drive ファイルリソース
#[derive(Deserialize, Debug, Clone)]
pub struct DriveFile {
    pub id: String,
    pub name: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    /// サイズは文字列で返される。**フォルダーには `size` が無い**ので 0 に落ちる。
    ///
    /// **Google ドキュメント等のネイティブ形式にも `size` は返る**（実測 2026-08-26:
    /// document で 25403、spreadsheet で 15836〜33592）。ここに「native 形式は size を持たない」
    /// と書いてあったのは誤りだった（#1868）。ただし**この値は本体バイトの量ではない**——
    /// そもそも本体バイトが無く（`?alt=media` は 403）、`export` が返す実バイト数とは桁が違う
    /// （同じ document を docx へ書き出すと 3,032,344 バイト＝約 119 倍）。一覧のこの値を
    /// ダウンロード量の見積もりに使わないこと。
    #[serde(default, deserialize_with = "deserialize_size")]
    pub size: u64,
    #[serde(rename = "modifiedTime", default)]
    pub modified_time: Option<String>,
    /// 作成日時（#1748）。`fields=` に `createdTime` を含めて要求したときだけ返る。
    #[serde(rename = "createdTime", default)]
    pub created_time: Option<String>,
    #[serde(default)]
    pub parents: Vec<String>,
    /// ブラウザーで開くための URL（#858）。`fields` に含めて要求したときだけ返る。
    #[serde(rename = "webViewLink", default)]
    pub web_view_link: Option<String>,
    /// ショートカットの参照先（#1869）。`fields` に含めて要求し、**かつその項目が
    /// ショートカットのときだけ**返る。
    #[serde(rename = "shortcutDetails", default)]
    pub shortcut_details: Option<ShortcutDetails>,
    /// ごみ箱に入っているか（#2165）。`fields` に含めて要求したときだけ返る（要求しなければ
    /// 既定の `false`）。**親フォルダーがごみ箱に入った子孫も真**——Drive は「明示的に」と
    /// 「親から」を区別せずこの 1 つで答える。
    #[serde(default)]
    pub trashed: bool,
}

/// ショートカット（`application/vnd.google-apps.shortcut`）の参照先（#1869）。
///
/// 中の 2 つが `Option` なのは、**参照先が消えている・権限が無いとフィールドごと落ちる**
/// ため（#1847 の `web_link` で `content_modified_at` が欠落したのと同じ形）。欠けたときに
/// 何を答えるかは読む側が決める——[`DriveFile::effective_mime`] は自分の mime へ、
/// [`DriveFile::shortcut_target_id`] は `None` へ落ちる。
#[derive(Deserialize, Debug, Clone)]
pub struct ShortcutDetails {
    #[serde(rename = "targetId", default)]
    pub target_id: Option<String>,
    #[serde(rename = "targetMimeType", default)]
    pub target_mime_type: Option<String>,
}

fn deserialize_size<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let s: Option<String> = Option::deserialize(deserializer)?;
    Ok(s.and_then(|v| v.parse().ok()).unwrap_or(0))
}

/// `files.list` のレスポンスラッパー
#[derive(Deserialize, Debug)]
pub struct FileListResponse {
    #[serde(default)]
    pub files: Vec<DriveFile>,
    #[serde(rename = "nextPageToken", default)]
    pub next_page_token: Option<String>,
}

/// Drive が返す RFC 3339 の日時を [`SystemTime`] へ変換する。
///
/// 更新日時と作成日時で**同じ 1 つの関数**を通す。片方だけ別の書き方をすると、綴りを
/// 取り違えても値の形が同じで気付けない（#1748）。
fn parse_drive_time(text: Option<&str>) -> Option<SystemTime> {
    let dt = chrono::DateTime::parse_from_rfc3339(text?).ok()?;
    Some(
        SystemTime::UNIX_EPOCH
            + std::time::Duration::new(dt.timestamp().max(0) as u64, dt.timestamp_subsec_nanos()),
    )
}

impl DriveFile {
    /// 種別を決める mime。**ショートカットなら参照先のもの**（#1869）。
    ///
    /// 判定材料は `shortcutDetails` が在るかどうかだけで、`mimeType` が
    /// `application/vnd.google-apps.shortcut` かは見ない。Drive はこのフィールドを
    /// ショートカットにしか付けないので**同じ答えを返す 2 つ目の綴り**になり、片方を壊しても
    /// 出力が変わらない＝どちらの変異も素通りする（#1842）。規則は 1 本に絞る。
    ///
    /// 参照先が消えている・権限が無いと `targetMimeType` は落ちるので、そのときは自分の
    /// mime（＝ショートカット）に戻る。リンク切れは**ファイルとして並ぶ**——開いても降りられ
    /// ないのは変わらないが、フォルダーのふりをして「空のフォルダー」に見えるよりは正しい。
    pub fn effective_mime(&self) -> &str {
        self.shortcut_details
            .as_ref()
            .and_then(|d| d.target_mime_type.as_deref())
            .unwrap_or(&self.mime_type)
    }

    /// ショートカットの参照先 id（#1869）。ショートカットでない・参照先が辿れないなら `None`。
    pub fn shortcut_target_id(&self) -> Option<&str> {
        self.shortcut_details
            .as_ref()
            .and_then(|d| d.target_id.as_deref())
    }

    pub fn to_file_item(&self) -> FileItem {
        let file_type = if self.effective_mime() == FOLDER_MIME {
            FileType::Directory
        } else {
            FileType::File
        };
        let last_modified = parse_drive_time(self.modified_time.as_deref());
        let created = parse_drive_time(self.created_time.as_deref());
        FileItem {
            name: self.name.clone(),
            path: PathBuf::from(format!("gdrive://{}", self.id)),
            file_type,
            size: self.size,
            last_modified,
            created,
            attributes: 0,
            reparse_tag: 0,
            // 所在（#1303）は再帰列挙する側だけが知る。通常の一覧では常に None。
            relative_dir: None,
            // 細分種別（#1873）は「書き出しを要するネイティブ形式か」だけを運ぶ（#1874）。
            // Web URL（`open?id={id}`）は種別に依らず Google 側が振り分けるので、#1873 の
            // 用途（Box のパスコピー）では None のままでよかったが、**コピーと D&D は
            // 宛先の名前を決めるのに種別が要る**——`gdrive://{id}` は不透明 id で mime を
            // 含まず、名前を決める側（`copy_one_item` / 記述子の収集）は一覧が運んできた
            // 値しか持てない。
            //
            // 見るのは [`effective_mime`](Self::effective_mime)——**ショートカット（#1869）は
            // 参照先の種別**。参照先が Google ドキュメントなら、書き出す形式も宛先の名前も
            // 参照先のそれで決まる（引き直すのは id だけ）。
            subkind: GoogleNativeKind::from_mime(self.effective_mime())
                .map(ItemSubkind::GoogleNative),
        }
    }
}
