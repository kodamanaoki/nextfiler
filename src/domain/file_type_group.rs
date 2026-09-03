//! 拡張子グループ（実行 / 書庫 / 画像 / 動画 / 音声 / 文書）の単一定義。
//!
//! もとは `search://` の `type=` フィルター（#650）専用に
//! [`virtual_path::search_query`](crate::domain::virtual_path) の中で定義されていたが、
//! 拡張子別の色分け表示（#865）が同じ「拡張子 → グループ」の対応を必要としたため、
//! **検索にも描画にも依存しない domain 直下**へ引き上げた。
//!
//! 拡張子表を 2 か所に持つと、片方だけ更新して素通りする事故（#866 で同型の失敗をした）
//! が起きるため、グループ名・拡張子・列挙のすべてを [`file_type_groups!`] の 1 呼び出しから
//! 生成する。グループを 1 行足せば `ALL` も `parse` も `extensions` も同時に追随する。

/// グループ定義から enum・名前・拡張子表・全列挙をまとめて生成する。
///
/// 各行は `Variant => "url表記", [拡張子…]`。拡張子で判定しない擬似グループ
/// （`Folder` / `File`）は空リストで書く。
macro_rules! file_type_groups {
    ($(
        $(#[$meta:meta])*
        $variant:ident => $name:literal, [$($ext:literal),* $(,)?]
    );* $(;)?) => {
        /// 拡張子グループ（`type=image` 等）。Dolphin の DolphinQuery 相当。
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum FileTypeGroup {
            $(
                $(#[$meta])*
                $variant,
            )*
        }

        impl FileTypeGroup {
            /// 全グループ。表の網羅・重複を見張るテスト（拡張子がグループ間で重複していないか、
            /// 拡張子を持つグループすべてに既定色が割り当たっているか）が列挙に使う。
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];

            /// URL / Omnibar / 設定ファイルでの表記。
            pub fn as_str(&self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }

            /// [`as_str`](Self::as_str) の逆変換。未知の名前は `None`。
            pub fn parse(s: &str) -> Option<Self> {
                match s {
                    $($name => Some(Self::$variant),)*
                    _ => None,
                }
            }

            /// このグループに属する拡張子（小文字・ドットなし）。
            /// `Folder` / `File` は拡張子ではなく項目の種別で判定するため空。
            pub fn extensions(&self) -> &'static [&'static str] {
                match self {
                    $(Self::$variant => &[$($ext),*],)*
                }
            }

            /// 拡張子（小文字・ドットなし）が属するグループ。表に無ければ `None`。
            ///
            /// 拡張子はグループ間で重複しない（`extensions_are_unique_across_groups`）ので、
            /// 一致するグループは高々 1 つである。表は数十語しかないため線形に引く——
            /// 呼び出し側（ファイルタイプサマリー #1467）は集計後の行数ぶんしか引かない。
            /// 行ごとに引く描画は自前の `HashMap`（`FileColorTable`）を組むこと。
            pub fn for_extension(ext: &str) -> Option<Self> {
                Self::ALL
                    .iter()
                    .find(|g| g.extensions().contains(&ext))
                    .copied()
            }
        }
    };
}

file_type_groups! {
    /// 実行ファイル・インストーラー・スクリプト（#865）。
    Executable => "executable", [
        "exe", "com", "bat", "cmd", "ps1", "msi", "msix", "appx", "scr", "vbs", "vbe", "wsf",
    ];
    Image => "image", [
        "jpg", "jpeg", "png", "gif", "bmp", "tif", "tiff", "webp", "svg", "ico", "heic",
        "heif", "avif", "psd", "raw", "cr2", "nef", "arw", "dng",
    ];
    Audio => "audio", [
        "mp3", "wav", "flac", "aac", "m4a", "ogg", "oga", "opus", "wma", "aiff", "aif",
        "alac", "mid", "midi",
    ];
    Video => "video", [
        "mp4", "m4v", "mkv", "avi", "mov", "wmv", "flv", "webm", "mpg", "mpeg", "mts",
        "m2ts", "ts", "3gp",
    ];
    Document => "document", [
        "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md", "rtf", "odt",
        "ods", "odp", "csv", "epub", "html", "htm", "xml", "json",
    ];
    Archive => "archive", [
        "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "lzh",
        "lha", "cab", "iso",
    ];
    /// フォルダーのみ（検索専用の擬似グループ）。
    Folder => "folder", [];
    /// フォルダー以外すべて（検索専用の擬似グループ）。
    File => "file", [];
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn extensions_are_unique_across_groups() {
        // 拡張子 → 色の表（`FileColorTable`）はグループ順に `insert` して組むので、重複が
        // あると後から入れたグループが前を上書きする＝前のグループの色が静かに出なくなる。
        // 検索の `type=` も同じ表を引くため、影響は色分けだけに留まらない。表を足すときに
        // ここで落ちる。
        let mut owner: HashMap<&str, &'static str> = HashMap::new();
        for group in FileTypeGroup::ALL {
            for ext in group.extensions() {
                if let Some(prev) = owner.insert(ext, group.as_str()) {
                    panic!("拡張子 {ext} が {prev} と {} に重複", group.as_str());
                }
            }
        }
    }

    #[test]
    fn extensions_are_lowercase_and_dotless() {
        // 引く側（`FileColorTable::color_for_extension` / 検索の `matches`）はどちらも
        // 小文字・ドットなしに正規化した拡張子で照合するため、表側に大文字やドットが
        // 混じると、その行だけ永久に一致しなくなる。
        for group in FileTypeGroup::ALL {
            for ext in group.extensions() {
                assert!(
                    !ext.is_empty() && !ext.starts_with('.') && ext.to_lowercase() == *ext,
                    "{ext}（{}）は小文字・ドットなしでない",
                    group.as_str()
                );
            }
        }
    }

    #[test]
    fn pseudo_groups_have_no_extensions() {
        assert!(FileTypeGroup::Folder.extensions().is_empty());
        assert!(FileTypeGroup::File.extensions().is_empty());
    }

    #[test]
    fn for_extension_finds_the_owning_group() {
        // 表に載っている全拡張子が、載っているグループへ戻ってくること（`for_extension` が
        // 表の一部しか見ていない実装になったらここで落ちる）。
        for group in FileTypeGroup::ALL {
            for ext in group.extensions() {
                assert_eq!(
                    FileTypeGroup::for_extension(ext),
                    Some(*group),
                    "{ext} が {} へ戻らない",
                    group.as_str()
                );
            }
        }
    }

    #[test]
    fn for_extension_is_none_outside_the_table() {
        assert_eq!(FileTypeGroup::for_extension("unknownext"), None);
        // 引く側は小文字・ドットなしに正規化してから渡す約束なので、大文字は一致しない。
        assert_eq!(FileTypeGroup::for_extension("JPG"), None);
        assert_eq!(FileTypeGroup::for_extension(""), None);
    }

    #[test]
    fn name_round_trips() {
        for group in FileTypeGroup::ALL {
            assert_eq!(FileTypeGroup::parse(group.as_str()), Some(*group));
        }
        assert_eq!(FileTypeGroup::parse("nope"), None);
    }
}
