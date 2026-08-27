//! Google ドキュメント等のネイティブ形式を、持ち出せるバイト列へ書き出すときの形式表（#1874）。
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
//! そこで [`GoogleNativeKind`] 1 つから mime と拡張子の**両方**を出す。呼ぶ側は種別しか持たない。
//!
//! # 形式は固定（#1874 の第 1 版）
//!
//! Drive 自身のダウンロード既定に合わせる（ドキュメント→`.docx`、スプレッドシート→`.xlsx`、
//! スライド→`.pptx`、図形描画→`.png`）。設定や操作時のダイアログで選べるようにはしていない
//! ——形式を選ぶ UI は、コピー 1 回で 50 件のドキュメントに当たる経路では「毎回尋ねる」に
//! なりようがなく、既定を持つ以上まず既定を正しくするのが先だから。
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

    /// `files/{id}/export?mimeType=` へ渡す形式。
    pub fn export_mime(self) -> &'static str {
        match self {
            Self::Document => {
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            }
            Self::Spreadsheet => {
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            }
            Self::Presentation => {
                "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            }
            Self::Drawing => "image/png",
            Self::Script => "application/vnd.google-apps.script+json",
            Self::Video => "video/mp4",
        }
    }

    /// 宛先の名前へ足す拡張子（先頭の `.` は含まない）。
    pub fn extension(self) -> &'static str {
        match self {
            Self::Document => "docx",
            Self::Spreadsheet => "xlsx",
            Self::Presentation => "pptx",
            Self::Drawing => "png",
            Self::Script => "json",
            Self::Video => "mp4",
        }
    }

    /// 一覧に出ている名前から、書き出し先の名前と形式を決める。
    ///
    /// **拡張子は無条件に足す。** ネイティブ形式の名前は拡張子を持たないのが普通だが、Drive は
    /// 項目名に `.` を許すので `報告書.docx` という名前の Google ドキュメントが在りうる。それを
    /// 「もう付いている」と読んで足さないと、**中身が docx でない `報告書.docx`**（例えば
    /// スプレッドシートを docx 名で書き出したもの）と見分けが付かなくなる。Drive 自身の
    /// ダウンロードも同じく無条件に足して `報告書.docx.docx` を作る。
    pub fn plan(self, name: &str) -> ExportPlan {
        ExportPlan {
            file_name: format!("{}.{}", name, self.extension()),
            mime_type: self.export_mime(),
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

    /// **mime と拡張子は対で正しい。** 撃つ形式と作る名前が食い違うと、宛先には開けない
    /// ファイルが残る——しかもコピーは成功として報告される。
    #[test]
    fn export_mime_and_extension_agree() {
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
            assert_eq!(kind.export_mime(), mime, "{kind:?} の export mime");
            assert_eq!(kind.extension(), ext, "{kind:?} の拡張子");
            let plan = kind.plan("memo");
            assert_eq!(plan.mime_type, mime, "{kind:?} の計画の mime");
            assert_eq!(
                plan.file_name,
                format!("memo.{ext}"),
                "{kind:?} の計画の名前"
            );
        }
    }

    /// 名前に既に同じ拡張子が付いていても**足す**。Drive 自身のダウンロードと同じ規約で、
    /// 「付いているから省く」と中身の違う同名を見分けられなくなる。
    #[test]
    fn extension_is_appended_even_when_the_name_already_has_one() {
        assert_eq!(
            GoogleNativeKind::Document.plan("報告書.docx").file_name,
            "報告書.docx.docx"
        );
        assert_eq!(
            GoogleNativeKind::Spreadsheet.plan("集計.csv").file_name,
            "集計.csv.xlsx"
        );
    }
}
