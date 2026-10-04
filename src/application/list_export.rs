//! 一覧の CSV/TSV エクスポート（#1366）の純粋な整形部分。
//!
//! ここが持つのは「行をどう組むか」「行をどう書式化するか」だけで、対象の確定（チェック行／
//! 表示中全行）・オプションダイアログ・保存ダイアログ・ジョブ投入は presentation 側が担う
//! （M2）。走査を伴うジョブ本体は
//! [`ExportListJob`](crate::application::job_manager::jobs::ExportListJob)。
//!
//! # 値の規則
//!
//! - 拡張子は [`FileItem::extension_str`] を通す——**名前から**取る。Google Drive / Box の
//!   `path` は `gdrive://{id}` のような不透明な識別子で、拡張子の判定には使えない
//!   （`FileItem::extension_str` の doc と同じ理由）。フォルダーは常に空文字。
//! - サイズはファイルだけ。フォルダーの `size` は「フォルダー自身のサイズ」（多くの FS で 0）
//!   でしかなく、配下の合計ではない（[`crate::application::folder_size`] と同じ理由）ので、
//!   誤解を避けて空欄にする。
//! - 日時はローカル時刻（`chrono::DateTime<Local>`）。`SystemTime` のまま書き出すと
//!   タイムゾーンが伝わらない。
//! - 属性は Win32 の `FILE_ATTRIBUTE_*` ビットを `R`/`H`/`S`/`A` の頭文字へ変換する。domain 層と
//!   同じく、`windows` クレートへ依存させないため定数値を直接照合する
//!   （[`FileItem::is_hidden`] と同じ作法）。

use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::VirtualPath;
use std::time::SystemTime;

/// 出力形式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    Tsv,
}

/// 出力できる列の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportColumn {
    Name,
    Path,
    Extension,
    Size,
    Modified,
    Created,
    Attributes,
}

impl ExportColumn {
    /// 選べる列すべて（既定の列選択 UI の並び順そのもの）。
    pub const ALL: [ExportColumn; 7] = [
        ExportColumn::Name,
        ExportColumn::Path,
        ExportColumn::Extension,
        ExportColumn::Size,
        ExportColumn::Modified,
        ExportColumn::Created,
        ExportColumn::Attributes,
    ];

    /// 見出し行に出す表示名。
    pub fn header_label(self) -> String {
        match self {
            ExportColumn::Name => crate::fl!("export-list-col-name"),
            ExportColumn::Path => crate::fl!("export-list-col-path"),
            ExportColumn::Extension => crate::fl!("export-list-col-extension"),
            ExportColumn::Size => crate::fl!("export-list-col-size"),
            ExportColumn::Modified => crate::fl!("export-list-col-modified"),
            ExportColumn::Created => crate::fl!("export-list-col-created"),
            ExportColumn::Attributes => crate::fl!("export-list-col-attributes"),
        }
    }
}

/// エクスポートの設定。オプションダイアログ（M2）が組み立て、ジョブへそのまま渡す。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportOptions {
    pub format: ExportFormat,
    /// UTF-8 の BOM を先頭へ置くか。Excel で開く前提の既定は `true`
    /// （BOM が無いと非 ASCII 文字を Shift_JIS と誤認する）。
    pub bom: bool,
    pub columns: Vec<ExportColumn>,
    /// フォルダーの配下を再帰的に含めるか。
    pub recursive: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Csv,
            bom: true,
            columns: vec![
                ExportColumn::Name,
                ExportColumn::Path,
                ExportColumn::Size,
                ExportColumn::Modified,
            ],
            recursive: false,
        }
    }
}

/// 出力の 1 行ぶん。値はすべて表示用に確定済み（列の並びは [`render`] が
/// [`ExportOptions::columns`] の順で見る）。
#[derive(Clone, Debug)]
pub struct ExportRow {
    pub name: String,
    /// 表示用のパス（[`DisplayPathFn`] が項目から組む）。
    pub path: String,
    /// 拡張子（先頭のドットを含まない）。フォルダーは空文字。
    pub extension: String,
    /// ファイルのバイト数。フォルダーは `None`（空欄で出す）。
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    /// `FILE_ATTRIBUTE_*` のビット集合（持たない FS は 0）。
    pub attributes: u32,
}

impl ExportRow {
    /// `item` と、既に組み立て済みの表示用パスから 1 行を作る。
    pub fn from_item(item: &FileItem, display_path: String) -> Self {
        let is_dir = item.is_dir();
        Self {
            name: item.name.clone(),
            path: display_path,
            extension: if is_dir {
                String::new()
            } else {
                item.extension_str().unwrap_or("").to_string()
            },
            size: if is_dir { None } else { Some(item.size) },
            modified: item.last_modified,
            created: item.created,
            attributes: item.attributes,
        }
    }
}

/// 行 1 つを「パス」列の文字列にする関数。presentation 側（クリップボードへのパスのコピーと
/// 同じ規則）が組んでジョブへ渡す。第 1 引数は**その行の所在**（`is_dir`・`subkind` は項目から取る）。
///
/// 所在はジョブが組む（#2434）。トップレベルの行は対象確定時の
/// [`ExportTarget::location`](crate::application::job_manager::jobs::ExportTarget::location)、
/// 子の行は親の所在の `sibling_from_fs_path(&child.path)`。列挙が返す `item.path` は FS 境界の
/// パスで、接続型 FS（SFTP / FTP / WebDAV / S3）とアーカイブではスキーム・ホスト・書庫の所在を
/// 持たないので、項目の `path` だけから所在を読むとそれらが落ちる。
///
/// **子の行も親の表示パスへ名前を継がず、この関数で項目そのものから作る。** 表示パスは FS で
/// 形が違い（Google Drive / Box は `…open?id={id}` のような ID の URL、OneDrive は
/// エンコード済みの webUrl）、名前を継ぐとどこも指さない文字列になる（PR レビュー指摘）。
pub type DisplayPathFn = std::sync::Arc<dyn Fn(&VirtualPath, &FileItem) -> String + Send + Sync>;

/// `FILE_ATTRIBUTE_READONLY` / `HIDDEN` / `SYSTEM` / `ARCHIVE` の順に立っているものを
/// `R`/`H`/`S`/`A` で連結する。domain 層と同じく、`windows` クレートへ依存させないため
/// 定数値を直接照合する。
fn attribute_letters(attributes: u32) -> String {
    const FILE_ATTRIBUTE_READONLY: u32 = 0x0000_0001;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x0000_0004;
    const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x0000_0020;

    let mut letters = String::new();
    if attributes & FILE_ATTRIBUTE_READONLY != 0 {
        letters.push('R');
    }
    if attributes & FILE_ATTRIBUTE_HIDDEN != 0 {
        letters.push('H');
    }
    if attributes & FILE_ATTRIBUTE_SYSTEM != 0 {
        letters.push('S');
    }
    if attributes & FILE_ATTRIBUTE_ARCHIVE != 0 {
        letters.push('A');
    }
    letters
}

/// ローカル時刻へ変換して書式化する（`%Y-%m-%d %H:%M:%S`）。
fn format_local_time(time: SystemTime) -> String {
    let local: chrono::DateTime<chrono::Local> = time.into();
    local.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// 列 1 つぶんの表示値を取り出す（空欄は空文字列）。
fn field_value(row: &ExportRow, column: ExportColumn) -> String {
    match column {
        ExportColumn::Name => row.name.clone(),
        ExportColumn::Path => row.path.clone(),
        ExportColumn::Extension => row.extension.clone(),
        ExportColumn::Size => row.size.map(|s| s.to_string()).unwrap_or_default(),
        ExportColumn::Modified => row.modified.map(format_local_time).unwrap_or_default(),
        ExportColumn::Created => row.created.map(format_local_time).unwrap_or_default(),
        ExportColumn::Attributes => attribute_letters(row.attributes),
    }
}

/// RFC 4180 に沿って、必要なときだけ値を `"` で囲む（区切り文字・`"`・CR・LF のいずれかを
/// 含むとき）。内部の `"` は `""` に二重化する。
fn quote_if_needed(value: &str, separator: u8) -> String {
    let needs_quote = value.as_bytes().contains(&separator)
        || value.contains('"')
        || value.contains('\r')
        || value.contains('\n');
    if !needs_quote {
        return value.to_string();
    }
    format!("\"{}\"", value.replace('"', "\"\""))
}

/// 1 行ぶんを区切り文字で継ぎ、CRLF で終端して `out` へ積む。
fn write_row(out: &mut Vec<u8>, values: &[String], separator: u8) {
    for (i, value) in values.iter().enumerate() {
        if i > 0 {
            out.push(separator);
        }
        out.extend_from_slice(quote_if_needed(value, separator).as_bytes());
    }
    out.extend_from_slice(b"\r\n");
}

/// 行の集合をオプションどおりの形式へ書式化する。
///
/// 先頭に BOM（`options.bom` のとき `EF BB BF`）→ 見出し行 → 各データ行の順。値の書き換え
/// （数式化対策など）はしない——それをするなら Excel 側の設定で防ぐべきもので、ここで
/// 利用者のデータを黙って変えると別の問題（先頭に `'` が付いたまま検索に混ざる等）になる。
///
/// ジョブは全体を 1 度に組まず、[`render_header`] と [`render_row`] で 1 行ずつ書き出す
/// （大きな一覧を全件メモリに積まないため）。`render` はその 2 つを繋いだものと常に一致する。
pub fn render(rows: &[ExportRow], options: &ExportOptions) -> Vec<u8> {
    let mut out = render_header(options);
    for row in rows {
        out.extend_from_slice(&render_row(row, options));
    }
    out
}

fn separator_of(options: &ExportOptions) -> u8 {
    match options.format {
        ExportFormat::Csv => b',',
        ExportFormat::Tsv => b'\t',
    }
}

/// ファイルの先頭——BOM（`options.bom` のとき）と見出し行。
pub fn render_header(options: &ExportOptions) -> Vec<u8> {
    let mut out = Vec::new();
    if options.bom {
        out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    let headers: Vec<String> = options.columns.iter().map(|c| c.header_label()).collect();
    write_row(&mut out, &headers, separator_of(options));
    out
}

/// データ 1 行（CRLF 終端）。
pub fn render_row(row: &ExportRow, options: &ExportOptions) -> Vec<u8> {
    let values: Vec<String> = options
        .columns
        .iter()
        .map(|&c| field_value(row, c))
        .collect();
    let mut out = Vec::new();
    write_row(&mut out, &values, separator_of(options));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn file_row(name: &str, path: &str, size: u64) -> ExportRow {
        ExportRow {
            name: name.to_string(),
            path: path.to_string(),
            extension: String::new(),
            size: Some(size),
            modified: None,
            created: None,
            attributes: 0,
        }
    }

    fn as_text(bytes: &[u8]) -> String {
        String::from_utf8(bytes.to_vec()).expect("UTF-8 のはず")
    }

    /// `,` `"` CR LF を含む値は囲まれ、内部の `"` は二重化される。
    #[test]
    fn render_quotes_fields_with_separator_quote_and_newlines() {
        let rows = vec![ExportRow {
            name: "a,b\"c\r\nd".to_string(),
            path: "plain".to_string(),
            extension: String::new(),
            size: None,
            modified: None,
            created: None,
            attributes: 0,
        }];
        let options = ExportOptions {
            format: ExportFormat::Csv,
            bom: false,
            columns: vec![ExportColumn::Name, ExportColumn::Path],
            recursive: false,
        };
        // 引用符の中に改行があるので行へ割らない——見出し行の後ろをそのまま比べる。
        let text = as_text(&render(&rows, &options));
        let (_, data) = text.split_once("\r\n").expect("見出し行があるはず");
        assert_eq!(
            data, "\"a,b\"\"c\r\nd\",plain\r\n",
            "区切り文字・引用符・CR・LF を含む値は囲まれ、内部の \" は二重化されるべき"
        );
    }

    /// TSV ではタブ入りの値が囲まれ、カンマだけの値は囲まれない。
    #[test]
    fn render_tsv_quotes_tab_but_not_comma() {
        let rows = vec![ExportRow {
            name: "a\tb".to_string(),
            path: "x,y".to_string(),
            extension: String::new(),
            size: None,
            modified: None,
            created: None,
            attributes: 0,
        }];
        let options = ExportOptions {
            format: ExportFormat::Tsv,
            bom: false,
            columns: vec![ExportColumn::Name, ExportColumn::Path],
            recursive: false,
        };
        let text = as_text(&render(&rows, &options));
        let (_, data) = text.split_once("\r\n").expect("見出し行があるはず");
        assert_eq!(
            data, "\"a\tb\"\tx,y\r\n",
            "タブを含む値は囲まれ、カンマだけの値は TSV では囲まれないべき"
        );
    }

    /// BOM の有無で先頭バイトが変わる。
    #[test]
    fn render_bom_toggle() {
        let rows: Vec<ExportRow> = Vec::new();
        let columns = vec![ExportColumn::Name];

        let with_bom = render(
            &rows,
            &ExportOptions {
                format: ExportFormat::Csv,
                bom: true,
                columns: columns.clone(),
                recursive: false,
            },
        );
        assert_eq!(&with_bom[0..3], &[0xEF, 0xBB, 0xBF]);

        let without_bom = render(
            &rows,
            &ExportOptions {
                format: ExportFormat::Csv,
                bom: false,
                columns,
                recursive: false,
            },
        );
        assert!(
            without_bom.starts_with(ExportColumn::Name.header_label().as_bytes()),
            "BOM 無しは見出しから始まるべき"
        );
    }

    /// 列順は `options.columns` のとおりで、各行は CRLF で終端される。
    #[test]
    fn render_follows_column_order_and_crlf() {
        let rows = vec![file_row("b.txt", "b.txt", 10)];
        let options = ExportOptions {
            format: ExportFormat::Csv,
            bom: false,
            columns: vec![ExportColumn::Path, ExportColumn::Name],
            recursive: false,
        };
        let bytes = render(&rows, &options);
        let text = as_text(&bytes);
        let mut lines = text.split("\r\n");
        assert_eq!(
            lines.next().unwrap(),
            format!(
                "{},{}",
                ExportColumn::Path.header_label(),
                ExportColumn::Name.header_label()
            )
        );
        assert_eq!(lines.next().unwrap(), "b.txt,b.txt");
        assert!(bytes.ends_with(b"\r\n"), "最終行の後にも CRLF があるべき");
    }

    /// フォルダーはサイズと拡張子が空欄。
    #[test]
    fn directory_size_and_extension_are_blank() {
        let dir = ExportRow::from_item(
            &FileItem::new(
                "sub.dir".to_string(),
                std::path::PathBuf::from(r"C:\sub.dir"),
                crate::domain::file_system::FileType::Directory,
                4096,
                None,
                0,
            ),
            "sub.dir".to_string(),
        );
        assert_eq!(dir.size, None);
        assert_eq!(dir.extension, "");
    }

    /// 日時を持たない項目は空欄。
    #[test]
    fn missing_dates_are_blank() {
        let rows = vec![ExportRow {
            name: "x".to_string(),
            path: "x".to_string(),
            extension: String::new(),
            size: None,
            modified: None,
            created: None,
            attributes: 0,
        }];
        let options = ExportOptions {
            format: ExportFormat::Csv,
            bom: false,
            columns: vec![ExportColumn::Modified, ExportColumn::Created],
            recursive: false,
        };
        let text = as_text(&render(&rows, &options));
        assert_eq!(text.lines().nth(1).unwrap(), ",");
    }

    /// 属性は R/H/S/A の順で連結される。
    #[test]
    fn attributes_letters_in_rhsa_order() {
        const READONLY: u32 = 0x1;
        const HIDDEN: u32 = 0x2;
        const SYSTEM: u32 = 0x4;
        const ARCHIVE: u32 = 0x20;
        assert_eq!(attribute_letters(0), "");
        assert_eq!(attribute_letters(READONLY), "R");
        assert_eq!(
            attribute_letters(READONLY | HIDDEN | SYSTEM | ARCHIVE),
            "RHSA"
        );
        assert_eq!(attribute_letters(HIDDEN | ARCHIVE), "HA");
    }

    /// 時刻の書式化そのもの（ローカル時刻・秒単位）。
    #[test]
    fn format_local_time_uses_seconds_precision() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(0);
        let formatted = format_local_time(t);
        // タイムゾーンで日付が前後しうるので、書式そのもの（長さと区切り文字）だけを見る。
        assert_eq!(formatted.len(), "YYYY-mm-dd HH:MM:SS".len());
        assert_eq!(formatted.as_bytes()[4], b'-');
        assert_eq!(formatted.as_bytes()[7], b'-');
        assert_eq!(formatted.as_bytes()[10], b' ');
    }
}
