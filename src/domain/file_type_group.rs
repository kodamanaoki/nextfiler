//! 拡張子グループ（実行 / 書庫 / 画像 / 動画 / 音声 / 文書）の単一定義。
//!
//! もとは `search://` の `type=` フィルタ（#650）専用に
//! [`virtual_path::search_query`](crate::domain::virtual_path) の中で定義されていたが、
//! 拡張子別の色分け表示（#865）が同じ「拡張子 → グループ」の対応を必要としたため、
//! **検索にも描画にも依存しない domain 直下**へ引き上げた。
//!
//! 拡張子表を 2 か所に持つと、片方だけ更新して素通りする事故（#866 で同型の失敗をした）
//! が起きるため、グループ名・拡張子・列挙のすべてを [`file_type_groups!`] の 1 呼び出しから
//! 生成する。グループを 1 行足せば `ALL` も `parse` も `of_extension` も同時に追随する。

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
            /// 全グループ。検索の候補列挙と、色分けの既定パレット構築が共有する。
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

impl FileTypeGroup {
    /// 拡張子（ドットなし。大文字小文字は問わない）が属するグループ。どこにも属さなければ `None`。
    ///
    /// 拡張子を持たない項目・ディレクトリの判定は呼び出し側の責務。擬似グループ
    /// （`Folder` / `File`）は拡張子表が空なので決してここから返らない。
    pub fn of_extension(ext: &str) -> Option<Self> {
        // 拡張子は ASCII 前提ではないため `to_lowercase`（`to_ascii_lowercase` ではない）。
        let lower = ext.to_lowercase();
        Self::ALL
            .iter()
            .copied()
            .find(|g| g.extensions().contains(&lower.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn every_extension_maps_back_to_its_own_group() {
        // 単一定義から生成しているので、表と逆引きが食い違うことは本来ない。
        // それでも押さえるのは、将来 `of_extension` に索引や早期 return を足したときに
        // 「一部の拡張子だけ引けない」退行を検出できるようにするため。
        for group in FileTypeGroup::ALL {
            for ext in group.extensions() {
                assert_eq!(
                    FileTypeGroup::of_extension(ext),
                    Some(*group),
                    "{ext} が {} へ戻らない",
                    group.as_str()
                );
            }
        }
    }

    #[test]
    fn extensions_are_unique_across_groups() {
        // 重複があると `of_extension` は宣言順で先に来たグループを返す＝後ろのグループの色が
        // 静かに出なくなる。表を足すときにここで落ちる。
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
        // 逆引きは小文字化した拡張子で `contains` するため、表側に大文字やドットが混じると
        // その行だけ永久に一致しなくなる。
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
    fn of_extension_is_case_insensitive() {
        assert_eq!(
            FileTypeGroup::of_extension("EXE"),
            Some(FileTypeGroup::Executable)
        );
        assert_eq!(
            FileTypeGroup::of_extension("Zip"),
            Some(FileTypeGroup::Archive)
        );
        assert_eq!(FileTypeGroup::of_extension("unknown-ext"), None);
    }

    #[test]
    fn pseudo_groups_have_no_extensions() {
        assert!(FileTypeGroup::Folder.extensions().is_empty());
        assert!(FileTypeGroup::File.extensions().is_empty());
    }

    #[test]
    fn name_round_trips() {
        for group in FileTypeGroup::ALL {
            assert_eq!(FileTypeGroup::parse(group.as_str()), Some(*group));
        }
        assert_eq!(FileTypeGroup::parse("nope"), None);
    }
}
