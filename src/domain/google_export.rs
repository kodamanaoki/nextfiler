//! Google ドキュメント等のネイティブ形式を、持ち出せるバイト列へ書き出すときの形式表
//! （#1874 / #1885）。
//!
//! Drive のネイティブ形式（`application/vnd.google-apps.*`）は Drive 上にしか実体が無く、
//! `?alt=media` は 403 を返す（#1868）。中身を外へ運ぶには `files/{id}/export?mimeType=…` で
//! **別の形式へ変換して**もらうしかない。
//!
//! # ここが唯一の対応表である理由
//!
//! 書き出しは 2 か所へ同時に効く——**撃つ URL の `mimeType`**（infrastructure の reader）と、
//! **宛先に作る名前の拡張子**（application のコピー / presentation の記述子）。この 2 つが
//! 別々の綴りを持つと、片方を壊しても出力の形が変わらず**どちらの変異も素通りする**（#1842 で
//! 学んだ「同じ答えを返す 2 つ目の綴り」）。`docx` を要求して `.xlsx` を作る、という食い違いは
//! 利用者から見て「開けないファイル」でしかない。
//!
//! そこで [`ExportFormatSpec`] 1 つが mime と拡張子の**両方**を持ち、形式 1 つにつき綴りは
//! ここ 1 か所しか無い。`pdf` のように 4 つの種別へ現れる形式でも、書いてあるのは
//! [`PDF`] だけである。
//!
//! # 形式は選べる（#1885）
//!
//! 種別ごとに [`DocumentFormat`] / [`SpreadsheetFormat`] / [`PresentationFormat`] /
//! [`DrawingFormat`] を持ち、[`GoogleExportFormats`] がその 4 つを束ねる。**種別ごとに別の
//! 型にしてあるので、スプレッドシートへ `epub` を選ぶといった組み合わせは書けない**
//! ——[`GoogleNativeKind::spec`] は `match` で種別から対応する型のフィールドを引くだけで、
//! 不正な組み合わせを実行時に弾く腕が要らない（#1873 で学んだ「enum に variant を足しても
//! コンパイラは守らない」の裏返しで、**組み合わせを表現できない型にする**）。
//!
//! 既定は Drive 自身のダウンロード既定（ドキュメント→`.docx`、スプレッドシート→`.xlsx`、
//! スライド→`.pptx`、図形描画→`.png`）で、#1874 の固定値そのもの。設定を書かない利用者の
//! 出力は変わらない。
//!
//! Apps Script と Vids は Drive が 1 形式しか返さないので選択を持たない。**選択肢が 1 つの
//! コンボを出さない**のは、設定できるかのように見せて実は何も変えられないため。
//!
//! # 選択はどうやって書き出す側へ届くか
//!
//! [`ExportFormatCell`] を Google Drive の `FileSystem` インスタンスが持ち、`export_plan` が
//! そこから読む。**設定を配るのではなく解決済みの値を配る**（#1375 / #1502 と同じ形）。
//!
//! 書き出しを通る 2 経路——クロス FS コピー（`copy_one_item`）と外部への D&D／貼り付け
//! （`virtual_data_object` の記述子収集）——は**どちらも FS の `export_plan` を呼ぶ**ので、
//! セルが 1 つであることがそのまま「2 経路が同じ選択を見る」を意味する。経路ごとに設定を
//! 引き回す形（#1486 の `TransferPolicy`）は採らない——外部 D&D は `EntrySet` 経由で
//! ジョブ層を通らず、同じ手が使えない。
//!
//! **代償**: セルは実行中に書き換わるので、コピー中に設定を変えると同一ジョブの中で項目
//! ごとに形式が変わりうる。`TransferPolicy` の「同じ操作の途中で 2 つの世代が混ざらない」
//! 規約はここでは成立しない。宛先の名前と中身は常に対で正しく（[`ExportFormatSpec`] が
//! 対を保つ）、失われるものは無いので、経路を貫く配線と引き換えに受け入れている。
//!
//! # 書き出せない種別は「できない」のまま
//!
//! フォーム / サイト / マップ / Jamboard は `export` の対象外で、[`from_mime`] が `None` を返す。
//! その項目は #1868 の [`AppError::GoogleDriveNotDownloadable`] へ落ちたままになる——**あの
//! 実装は #1874 の後も生きている**。「全部のネイティブ形式が運べるようになった」ではない。
//!
//! [`from_mime`]: GoogleNativeKind::from_mime
//! [`AppError::GoogleDriveNotDownloadable`]: crate::domain::error::AppError::GoogleDriveNotDownloadable

use super::file_system::ExportPlan;
use std::sync::{Arc, RwLock};

/// 書き出す形式 1 つぶん——**撃つ `mimeType` と足す拡張子の対**。
///
/// 対で 1 つの値にしてあるので、片方だけを差し替えることができない。`docx` を要求して
/// `.xlsx` を作る食い違いは、型の上で表現できない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportFormatSpec {
    /// `files/{id}/export?mimeType=` へ渡す形式。
    pub mime: &'static str,
    /// 宛先の名前へ足す拡張子（先頭の `.` は含まない）。
    pub extension: &'static str,
}

// ── 形式の綴り（**1 形式につきここ 1 か所**）─────────────────────────────
//
// 綴りは Drive の公開仕様（Export MIME types）のもの。1 文字でも違うと 400 が返り、
// 利用者から見て「その形式だけ書き出せない」になる。

/// Microsoft Word。
pub const DOCX: ExportFormatSpec = ExportFormatSpec {
    mime: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    extension: "docx",
};
/// OpenDocument テキスト。
pub const ODT: ExportFormatSpec = ExportFormatSpec {
    mime: "application/vnd.oasis.opendocument.text",
    extension: "odt",
};
/// リッチテキスト。
pub const RTF: ExportFormatSpec = ExportFormatSpec {
    mime: "application/rtf",
    extension: "rtf",
};
/// PDF。**4 つの種別すべてが選べる唯一の形式**なので、綴りはここにしか無い。
pub const PDF: ExportFormatSpec = ExportFormatSpec {
    mime: "application/pdf",
    extension: "pdf",
};
/// プレーンテキスト（ドキュメントとスライドが選べる）。
pub const TXT: ExportFormatSpec = ExportFormatSpec {
    mime: "text/plain",
    extension: "txt",
};
/// EPUB。
pub const EPUB: ExportFormatSpec = ExportFormatSpec {
    mime: "application/epub+zip",
    extension: "epub",
};
/// Markdown。
pub const MD: ExportFormatSpec = ExportFormatSpec {
    mime: "text/markdown",
    extension: "md",
};
/// Microsoft Excel。
pub const XLSX: ExportFormatSpec = ExportFormatSpec {
    mime: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    extension: "xlsx",
};
/// OpenDocument スプレッドシート。
pub const ODS: ExportFormatSpec = ExportFormatSpec {
    mime: "application/vnd.oasis.opendocument.spreadsheet",
    extension: "ods",
};
/// CSV。**先頭のシートだけ**が書き出される（Drive の仕様）。
pub const CSV: ExportFormatSpec = ExportFormatSpec {
    mime: "text/csv",
    extension: "csv",
};
/// TSV。CSV と同じく**先頭のシートだけ**。
pub const TSV: ExportFormatSpec = ExportFormatSpec {
    mime: "text/tab-separated-values",
    extension: "tsv",
};
/// Microsoft PowerPoint。
pub const PPTX: ExportFormatSpec = ExportFormatSpec {
    mime: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    extension: "pptx",
};
/// OpenDocument プレゼンテーション。
pub const ODP: ExportFormatSpec = ExportFormatSpec {
    mime: "application/vnd.oasis.opendocument.presentation",
    extension: "odp",
};
/// PNG 画像。
pub const PNG: ExportFormatSpec = ExportFormatSpec {
    mime: "image/png",
    extension: "png",
};
/// JPEG 画像。拡張子は Drive の表と揃えて `jpg`（`jpeg` ではない）。
pub const JPEG: ExportFormatSpec = ExportFormatSpec {
    mime: "image/jpeg",
    extension: "jpg",
};
/// SVG 画像。
pub const SVG: ExportFormatSpec = ExportFormatSpec {
    mime: "image/svg+xml",
    extension: "svg",
};
/// Apps Script の JSON。**選択肢は無い**（Drive が他の形式を返さない）。
pub const SCRIPT_JSON: ExportFormatSpec = ExportFormatSpec {
    mime: "application/vnd.google-apps.script+json",
    extension: "json",
};
/// Vids の MP4。**選択肢は無い**。
pub const MP4: ExportFormatSpec = ExportFormatSpec {
    mime: "video/mp4",
    extension: "mp4",
};

/// 種別ごとの書き出し形式が共通して答えられること（#1885）。
///
/// 設定パネルの 4 つのコンボは中身が違うだけで**作りが完全に同じ**なので、これを通して
/// 1 本のコードで回す。並び・保存文字列・表示名はいずれも [`google_export_format!`] が同じ
/// 宣言から出しているので、trait を挟んでも単一ソースは崩れない。
///
/// 種別ごとに別の型のまま扱えるのがこの形の要点で、`dyn` にはしない——`DocumentFormat` を
/// 期待する場所へ `SpreadsheetFormat` を渡せてしまうと、[`GoogleExportFormats`] を型で
/// 分けた意味が消える。
pub trait ExportFormatChoice: Copy + Default + PartialEq + Sized + 'static {
    /// 選べる形式の全体（宣言順）。コンボの並びはこれ。
    fn all() -> &'static [Self];
    /// config へ書く文字列。
    fn config_key(self) -> &'static str;
    /// コンボに出す表示名。
    fn label(self) -> &'static str;
    /// config の文字列から復元する（未知・未設定は既定）。
    fn from_config_key(key: &str) -> Self;
}

/// 種別 1 つぶんの書き出し形式 enum を、**1 か所の宣言から**生成する（#1885）。
///
/// `ALL` と `spec()` / `config_key()` / `label()` を別々に書くと、形式を足したときに片方
/// だけ更新しても型検査を通ってしまう（`ALL` は単なる配列リテラルなので網羅を強制できない）。
/// マクロで同じ宣言から展開すれば、1 行足すだけで一覧・対応表・保存文字列・表示名・
/// それらを回すテストがすべて追随する（[`ArchiveFormat`] と同じ形）。
///
/// **先頭に書いた形式が既定**。既定は Drive 自身のダウンロード既定と揃えてあり、
/// 設定を書かない利用者の出力は #1874 のときから変わらない。
///
/// [`ArchiveFormat`]: crate::domain::archive_format::ArchiveFormat
macro_rules! google_export_format {
    (
        $(#[$meta:meta])*
        $name:ident {
            $( $variant:ident => $key:literal, $spec:expr, $label:literal );* $(;)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name {
            $( #[doc = $label] $variant, )*
        }

        impl $name {
            /// 選べる形式の全体（**宣言順**）。設定コンボの並びもここから出る。
            pub const ALL: &'static [$name] = &[ $( $name::$variant, )* ];

            /// 撃つ `mimeType` と足す拡張子。
            pub const fn spec(self) -> ExportFormatSpec {
                match self { $( $name::$variant => $spec, )* }
            }

            /// config へ書く文字列。**拡張子と同一**にして、config を人が読んで分かるように
            /// する（`ArchiveFormat::config_key` と同じ規約）。
            pub const fn config_key(self) -> &'static str {
                match self { $( $name::$variant => $key, )* }
            }

            /// 設定コンボに出す表示名。**形式名は固有名詞なので翻訳しない**
            /// （`ArchiveFormat::label` と同じ規約）。
            pub const fn label(self) -> &'static str {
                match self { $( $name::$variant => $label, )* }
            }

            /// config の文字列から復元する。**未知の値と未設定は既定へ倒す。**
            ///
            /// 綴りを間違えたときに黙って別の形式で書き出されるより、設定が効いていない
            /// ほうが気付ける（#1374 の `IconMode::from_config_str` と同じ倒し方）。
            /// `Option` で返して呼び出し側にフォールバックさせないのは、**倒し方を写す場所を
            /// 増やさない**ため——読む場所は config の 1 か所しか無い。
            pub fn from_config_key(key: &str) -> Self {
                let key = key.trim().to_ascii_lowercase();
                Self::ALL
                    .iter()
                    .copied()
                    .find(|f| f.config_key() == key)
                    .unwrap_or_default()
            }
        }

        impl Default for $name {
            /// 既定は宣言順の先頭＝Drive 自身のダウンロード既定（#1874 の固定値）。
            fn default() -> Self {
                Self::ALL[0]
            }
        }

        /// 設定パネルの 4 つのコンボを 1 本のコードで回すための口（固有メソッドへの転送）。
        impl ExportFormatChoice for $name {
            fn all() -> &'static [Self] {
                Self::ALL
            }
            fn config_key(self) -> &'static str {
                Self::config_key(self)
            }
            fn label(self) -> &'static str {
                Self::label(self)
            }
            fn from_config_key(key: &str) -> Self {
                Self::from_config_key(key)
            }
        }
    };
}

google_export_format! {
    /// Google ドキュメントの書き出し形式（#1885）。
    DocumentFormat {
        Docx => "docx", DOCX, "Microsoft Word (.docx)";
        Odt  => "odt",  ODT,  "OpenDocument (.odt)";
        Rtf  => "rtf",  RTF,  "Rich Text (.rtf)";
        Pdf  => "pdf",  PDF,  "PDF (.pdf)";
        Txt  => "txt",  TXT,  "Plain Text (.txt)";
        Epub => "epub", EPUB, "EPUB (.epub)";
        Md   => "md",   MD,   "Markdown (.md)";
    }
}

google_export_format! {
    /// Google スプレッドシートの書き出し形式（#1885）。
    ///
    /// **`csv` / `tsv` は先頭のシートだけ**が書き出される（Drive の仕様）。複数シートの
    /// ブックをこれで書き出すと、残りのシートは黙って落ちる。
    SpreadsheetFormat {
        Xlsx => "xlsx", XLSX, "Microsoft Excel (.xlsx)";
        Ods  => "ods",  ODS,  "OpenDocument (.ods)";
        Pdf  => "pdf",  PDF,  "PDF (.pdf)";
        Csv  => "csv",  CSV,  "CSV (.csv)";
        Tsv  => "tsv",  TSV,  "TSV (.tsv)";
    }
}

google_export_format! {
    /// Google スライドの書き出し形式（#1885）。
    PresentationFormat {
        Pptx => "pptx", PPTX, "Microsoft PowerPoint (.pptx)";
        Odp  => "odp",  ODP,  "OpenDocument (.odp)";
        Pdf  => "pdf",  PDF,  "PDF (.pdf)";
        Txt  => "txt",  TXT,  "Plain Text (.txt)";
    }
}

google_export_format! {
    /// Google 図形描画の書き出し形式（#1885）。
    DrawingFormat {
        Png  => "png", PNG,  "PNG (.png)";
        Pdf  => "pdf", PDF,  "PDF (.pdf)";
        Jpeg => "jpg", JPEG, "JPEG (.jpg)";
        Svg  => "svg", SVG,  "SVG (.svg)";
    }
}

/// 種別ごとに選ばれた書き出し形式（#1885）。
///
/// **種別ごとに別の型**なので、`document` へ `SpreadsheetFormat::Csv` を入れることはできない。
/// [`GoogleNativeKind::spec`] は種別からここのフィールドを引くだけで済み、「その組み合わせは
/// 無い」を実行時に弾く腕が要らない。
///
/// [`Default`] は 4 種別すべてが Drive 自身のダウンロード既定＝#1874 の固定値。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GoogleExportFormats {
    /// Google ドキュメント。
    pub document: DocumentFormat,
    /// Google スプレッドシート。
    pub spreadsheet: SpreadsheetFormat,
    /// Google スライド。
    pub presentation: PresentationFormat,
    /// Google 図形描画。
    pub drawing: DrawingFormat,
}

/// 書き出し形式の選択を、Google Drive の `FileSystem` インスタンスへ届ける共有セル（#1885）。
///
/// 起動時と設定変更時に [`set`](Self::set) で書き、`export_plan` が [`get`](Self::get) で
/// 読む。**書く場所は 1 か所・読む実体は 1 つ**なので、コピーと外部 D&D の 2 経路が違う
/// 世代の設定を見ることがない（モジュールの説明を参照）。
///
/// [`Clone`] は同じセルを指すハンドルの複製で、値の複製ではない。
#[derive(Debug, Clone, Default)]
pub struct ExportFormatCell(Arc<RwLock<GoogleExportFormats>>);

impl ExportFormatCell {
    /// 初期値を入れて作る。
    pub fn new(formats: GoogleExportFormats) -> Self {
        Self(Arc::new(RwLock::new(formats)))
    }

    /// 現在の選択。
    ///
    /// **錠が毒されていても中の値を読む。** ここで既定へ倒すと、無関係な場所の panic を
    /// きっかけに利用者の選択が黙って捨てられる。保持中に行うのは `Copy` の値の読み書き
    /// だけなので、毒されていても値そのものは壊れていない。
    pub fn get(&self) -> GoogleExportFormats {
        *self.0.read().unwrap_or_else(|e| e.into_inner())
    }

    /// 選択を入れ替える。設定を適用したときに呼ぶ。
    pub fn set(&self, formats: GoogleExportFormats) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = formats;
    }
}

/// `export` で持ち出せる Google ネイティブ形式の種別（#1874）。
///
/// **`mimeType` の綴りそのものを持ち回らない。** 種別へ畳んでおくと、対応表がこのモジュール
/// 1 か所に閉じ、一覧が運ぶ [`ItemSubkind`](super::file_system::ItemSubkind) も
/// `Copy` の小さな値のままでいられる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoogleNativeKind {
    /// Google ドキュメント。
    Document,
    /// Google スプレッドシート。
    Spreadsheet,
    /// Google スライド。
    Presentation,
    /// Google 図形描画。
    Drawing,
    /// Google Apps Script。
    Script,
    /// Google Vids。
    Video,
}

impl GoogleNativeKind {
    /// Drive の `mimeType` から種別を引く。**書き出せない種別と通常のファイルは `None`**。
    ///
    /// `None` は「変換しない」であって「壊れている」ではない。通常のファイルはそのまま
    /// `?alt=media` で運べるし、書き出せないネイティブ形式は #1868 の診断が受け止める。
    pub fn from_mime(mime: &str) -> Option<Self> {
        match mime {
            "application/vnd.google-apps.document" => Some(Self::Document),
            "application/vnd.google-apps.spreadsheet" => Some(Self::Spreadsheet),
            "application/vnd.google-apps.presentation" => Some(Self::Presentation),
            "application/vnd.google-apps.drawing" => Some(Self::Drawing),
            "application/vnd.google-apps.script" => Some(Self::Script),
            "application/vnd.google-apps.video" => Some(Self::Video),
            _ => None,
        }
    }

    /// 選択に従って、この種別を書き出す形式（#1885）。
    ///
    /// **Apps Script と Vids は選択を見ない。** Drive が 1 形式しか返さないので、
    /// 「選べる」と書ける場所がそもそも無い。
    pub const fn spec(self, formats: GoogleExportFormats) -> ExportFormatSpec {
        match self {
            Self::Document => formats.document.spec(),
            Self::Spreadsheet => formats.spreadsheet.spec(),
            Self::Presentation => formats.presentation.spec(),
            Self::Drawing => formats.drawing.spec(),
            Self::Script => SCRIPT_JSON,
            Self::Video => MP4,
        }
    }

    /// 一覧に出ている名前から、書き出し先の名前と形式を決める。
    ///
    /// **拡張子は無条件に足す。** ネイティブ形式の名前は拡張子を持たないのが普通だが、Drive は
    /// 項目名に `.` を許すので `報告書.docx` という名前の Google ドキュメントが在りうる。それを
    /// 「もう付いている」と読んで足さないと、**中身が docx でない `報告書.docx`**（例えば
    /// スプレッドシートを docx 名で書き出したもの）と見分けが付かなくなる。Drive 自身の
    /// ダウンロードも同じく無条件に足して `報告書.docx.docx` を作る。
    pub fn plan(self, name: &str, formats: GoogleExportFormats) -> ExportPlan {
        let spec = self.spec(formats);
        ExportPlan {
            file_name: format!("{}.{}", name, spec.extension),
            mime_type: spec.mime,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 6 種別の `mimeType` が種別へ写る。**綴りは Drive の公開仕様のもの**で、1 文字でも
    /// 違うと変換されないまま #1868 のエラーへ落ちる（＝利用者から見て「直っていない」）。
    #[test]
    fn known_native_mimes_map_to_kinds() {
        for (mime, expected) in [
            (
                "application/vnd.google-apps.document",
                GoogleNativeKind::Document,
            ),
            (
                "application/vnd.google-apps.spreadsheet",
                GoogleNativeKind::Spreadsheet,
            ),
            (
                "application/vnd.google-apps.presentation",
                GoogleNativeKind::Presentation,
            ),
            (
                "application/vnd.google-apps.drawing",
                GoogleNativeKind::Drawing,
            ),
            (
                "application/vnd.google-apps.script",
                GoogleNativeKind::Script,
            ),
            ("application/vnd.google-apps.video", GoogleNativeKind::Video),
        ] {
            assert_eq!(
                GoogleNativeKind::from_mime(mime),
                Some(expected),
                "{mime} が種別へ写ること"
            );
        }
    }

    /// **書き出せないネイティブ形式とフォルダーは `None`。** ここが `Some` に化けると、
    /// export できない項目へ `export` を撃って 403 を「変換に失敗した」と読ませることになる。
    /// 通常のファイル（`?alt=media` で運べる）も `None` でなければならない。
    #[test]
    fn non_exportable_mimes_have_no_kind() {
        for mime in [
            "application/vnd.google-apps.folder",
            "application/vnd.google-apps.form",
            "application/vnd.google-apps.site",
            "application/vnd.google-apps.map",
            "application/vnd.google-apps.jam",
            "application/vnd.google-apps.shortcut",
            "application/pdf",
            "text/plain",
            "",
        ] {
            assert_eq!(
                GoogleNativeKind::from_mime(mime),
                None,
                "{mime} は変換の対象外であること"
            );
        }
    }

    /// **既定は #1874 の固定値そのもの。** ここが動くと、設定を一度も書いていない利用者の
    /// 出力が黙って変わる——形式を足すときに宣言の**先頭**へ挿してしまう事故を止める。
    #[test]
    fn defaults_are_the_formats_drive_downloads_by_default() {
        let formats = GoogleExportFormats::default();
        for (kind, mime, ext) in [
            (
                GoogleNativeKind::Document,
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                "docx",
            ),
            (
                GoogleNativeKind::Spreadsheet,
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                "xlsx",
            ),
            (
                GoogleNativeKind::Presentation,
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                "pptx",
            ),
            (GoogleNativeKind::Drawing, "image/png", "png"),
            (
                GoogleNativeKind::Script,
                "application/vnd.google-apps.script+json",
                "json",
            ),
            (GoogleNativeKind::Video, "video/mp4", "mp4"),
        ] {
            let plan = kind.plan("memo", formats);
            assert_eq!(plan.mime_type, mime, "{kind:?} の既定の mime");
            assert_eq!(
                plan.file_name,
                format!("memo.{ext}"),
                "{kind:?} の既定の名前"
            );
        }
    }

    /// **選択した形式が mime と拡張子の両方へ同時に効く。** 片方だけに効く実装は、宛先に
    /// 開けないファイル（中身は pdf なのに名前は `.docx`）を残したうえで成功と報告する。
    #[test]
    fn selecting_a_format_changes_both_the_mime_and_the_extension() {
        let formats = GoogleExportFormats {
            document: DocumentFormat::Pdf,
            spreadsheet: SpreadsheetFormat::Csv,
            presentation: PresentationFormat::Odp,
            drawing: DrawingFormat::Svg,
        };
        for (kind, mime, name) in [
            (GoogleNativeKind::Document, "application/pdf", "memo.pdf"),
            (GoogleNativeKind::Spreadsheet, "text/csv", "memo.csv"),
            (
                GoogleNativeKind::Presentation,
                "application/vnd.oasis.opendocument.presentation",
                "memo.odp",
            ),
            (GoogleNativeKind::Drawing, "image/svg+xml", "memo.svg"),
        ] {
            let plan = kind.plan("memo", formats);
            assert_eq!(plan.mime_type, mime, "{kind:?} の mime");
            assert_eq!(plan.file_name, name, "{kind:?} の名前");
        }
    }

    /// **Apps Script と Vids は選択を見ない。** Drive が 1 形式しか返さないので、他の種別の
    /// 選択を変えてもここは動いてはいけない（「選べないものを選んだつもり」を作らない）。
    #[test]
    fn script_and_video_ignore_the_selection() {
        let formats = GoogleExportFormats {
            document: DocumentFormat::Pdf,
            spreadsheet: SpreadsheetFormat::Pdf,
            presentation: PresentationFormat::Pdf,
            drawing: DrawingFormat::Pdf,
        };
        assert_eq!(
            GoogleNativeKind::Script.plan("マクロ", formats).file_name,
            "マクロ.json"
        );
        assert_eq!(
            GoogleNativeKind::Video.plan("記録", formats).file_name,
            "記録.mp4"
        );
    }

    /// 名前に既に同じ拡張子が付いていても**足す**。Drive 自身のダウンロードと同じ規約で、
    /// 「付いているから省く」と中身の違う同名を見分けられなくなる。
    #[test]
    fn extension_is_appended_even_when_the_name_already_has_one() {
        let formats = GoogleExportFormats::default();
        assert_eq!(
            GoogleNativeKind::Document
                .plan("報告書.docx", formats)
                .file_name,
            "報告書.docx.docx"
        );
        assert_eq!(
            GoogleNativeKind::Spreadsheet
                .plan("集計.csv", formats)
                .file_name,
            "集計.csv.xlsx"
        );
    }

    /// 各 enum の `config_key` は**その enum の中で一意**で、`from_config_key` で往復する。
    /// 重複したキーがあると、後ろの形式を選んでも前の形式が復元されて設定が効かない。
    #[test]
    fn config_keys_are_unique_within_each_kind_and_round_trip() {
        macro_rules! check {
            ($ty:ident) => {{
                let mut seen: Vec<&str> = Vec::new();
                for f in $ty::ALL.iter().copied() {
                    let key = f.config_key();
                    assert!(
                        !seen.contains(&key),
                        "{}: config_key {key} が重複している",
                        stringify!($ty)
                    );
                    seen.push(key);
                    assert_eq!(
                        $ty::from_config_key(key),
                        f,
                        "{}: {key} が往復すること",
                        stringify!($ty)
                    );
                }
                assert!(!seen.is_empty(), "{}: ALL が空", stringify!($ty));
            }};
        }
        check!(DocumentFormat);
        check!(SpreadsheetFormat);
        check!(PresentationFormat);
        check!(DrawingFormat);
    }

    /// **config_key は拡張子と同じ綴り。** 別々にすると、config を読んだ利用者が
    /// 「`pdf` と書いたのに `.pdf` にならない」を切り分けられなくなる。
    #[test]
    fn config_keys_match_the_extension_they_produce() {
        macro_rules! check {
            ($ty:ident) => {
                for f in $ty::ALL.iter().copied() {
                    assert_eq!(
                        f.config_key(),
                        f.spec().extension,
                        "{}::{f:?} の config_key と拡張子",
                        stringify!($ty)
                    );
                }
            };
        }
        check!(DocumentFormat);
        check!(SpreadsheetFormat);
        check!(PresentationFormat);
        check!(DrawingFormat);
    }

    /// **未知・空・大文字・前後の空白は既定へ倒す。** 綴り間違いで黙って別の形式へ倒れる
    /// より、設定が効いていないほうが気付ける（#1374 と同じ）。
    #[test]
    fn unknown_config_keys_fall_back_to_the_default() {
        assert_eq!(DocumentFormat::from_config_key(""), DocumentFormat::Docx);
        assert_eq!(
            DocumentFormat::from_config_key("word"),
            DocumentFormat::Docx
        );
        assert_eq!(
            SpreadsheetFormat::from_config_key("epub"),
            SpreadsheetFormat::Xlsx,
            "他の種別でしか選べない形式も未知として扱う"
        );
        // 大小と前後の空白は吸収する（手で書いた config を素直に通す）。
        assert_eq!(
            DocumentFormat::from_config_key(" PDF "),
            DocumentFormat::Pdf
        );
        assert_eq!(DrawingFormat::from_config_key("Svg"), DrawingFormat::Svg);
    }

    /// **同じ形式は同じ綴り。** `pdf` は 4 つの種別に現れるが、mime と拡張子の綴りは
    /// [`PDF`] 1 か所しか無い——ここが割れると「ドキュメントの PDF は開けるが図形描画の
    /// PDF は開けない」のような、種別ごとにしか再現しない食い違いになる。
    #[test]
    fn the_same_format_has_the_same_spelling_in_every_kind() {
        assert_eq!(DocumentFormat::Pdf.spec(), PDF);
        assert_eq!(SpreadsheetFormat::Pdf.spec(), PDF);
        assert_eq!(PresentationFormat::Pdf.spec(), PDF);
        assert_eq!(DrawingFormat::Pdf.spec(), PDF);
        assert_eq!(DocumentFormat::Txt.spec(), TXT);
        assert_eq!(PresentationFormat::Txt.spec(), TXT);
    }

    /// 表示名は空でなく、**その形式の拡張子を含む**。コンボに `OpenDocument` が 2 つ並ぶ
    /// （ドキュメントの `.odt` とスプレッドシートの `.ods`）ので、拡張子まで出さないと
    /// どちらを選んでいるのか読めない。
    #[test]
    fn labels_name_the_extension_they_produce() {
        macro_rules! check {
            ($ty:ident) => {
                for f in $ty::ALL.iter().copied() {
                    let label = f.label();
                    assert!(
                        label.contains(&format!(".{}", f.spec().extension)),
                        "{}::{f:?} のラベル {label} が拡張子を含まない",
                        stringify!($ty)
                    );
                }
            };
        }
        check!(DocumentFormat);
        check!(SpreadsheetFormat);
        check!(PresentationFormat);
        check!(DrawingFormat);
    }

    /// セルは**同じ実体を共有する**。複製したハンドルへ書いた値が元のハンドルからも読める
    /// ——ここが値の複製になっていると、設定変更が生きている FS へ届かない。
    #[test]
    fn the_cell_shares_one_value_across_handles() {
        let cell = ExportFormatCell::default();
        assert_eq!(cell.get(), GoogleExportFormats::default());

        let handle = cell.clone();
        let next = GoogleExportFormats {
            document: DocumentFormat::Md,
            ..GoogleExportFormats::default()
        };
        cell.set(next);
        assert_eq!(handle.get(), next, "複製したハンドルからも新しい値が読める");
    }
}
