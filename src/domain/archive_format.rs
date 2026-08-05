//! 作成できるアーカイブ形式（#866）。
//!
//! 閲覧（`ArchiveProvider`）は形式ごとに独立したプロバイダーを持ち、「どの形式か」は
//! 「どのプロバイダーが `supports()` を返したか」でしか表現されていない。作成側は
//! 逆に、UI で選ばれた形式をジョブまで運ぶ必要があるため、ここで**形式そのものを表す型**
//! を定義する。読み側の拡張子リストとは目的が違う（あちらは「開けるか」、こちらは
//! 「書けるか」）ので統合しない。実際、閲覧できる `.rar` / `.iso` / `.lzh` などは
//! 書き込み手段が無くここには載らない。

/// 形式の一覧・拡張子・表示ラベルを **1 か所** から生成する。
///
/// `ALL` と `extension()` / `label()` を別々に書くと、形式を足したときに片方だけ更新して
/// も型検査を通ってしまう（`ALL` は単なる配列リテラルなので網羅を強制できない）。マクロで
/// 同じ定義から展開することで、ここに 1 行足せば一覧・拡張子・ラベル・それらを回す
/// テストがすべて追随する。
macro_rules! archive_formats {
    ($( $variant:ident => $ext:literal , $label:literal );* $(;)?) => {
        /// 圧縮コマンドで作成できるアーカイブ形式。
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum ArchiveFormat {
            $( #[doc = $label] $variant, )*
        }

        impl ArchiveFormat {
            /// UI の選択肢および走査対象の全形式（宣言順）。
            pub const ALL: &'static [ArchiveFormat] = &[ $( ArchiveFormat::$variant, )* ];

            /// ファイル名に付ける拡張子（先頭の `.` は含まない。複合拡張子は `tar.gz` の形）。
            pub const fn extension(self) -> &'static str {
                match self { $( ArchiveFormat::$variant => $ext, )* }
            }

            /// 形式選択コンボボックスに出す表示名。形式名は固有名詞なので翻訳しない。
            pub const fn label(self) -> &'static str {
                match self { $( ArchiveFormat::$variant => $label, )* }
            }
        }
    };
}

archive_formats! {
    Zip    => "zip",     "ZIP (.zip)";
    SevenZ => "7z",      "7z (.7z)";
    Tar    => "tar",     "TAR (.tar)";
    TarGz  => "tar.gz",  "TAR + gzip (.tar.gz)";
    TarBz2 => "tar.bz2", "TAR + bzip2 (.tar.bz2)";
    TarXz  => "tar.xz",  "TAR + xz (.tar.xz)";
    TarZst => "tar.zst", "TAR + zstd (.tar.zst)";
}

impl Default for ArchiveFormat {
    /// 既定は ZIP（#866 以前の唯一の形式）。設定に前回値が無いときの初期選択でもある。
    fn default() -> Self {
        ArchiveFormat::Zip
    }
}

impl ArchiveFormat {
    /// 設定ファイルへ保存する文字列。拡張子と同一にして、config を人が読んで分かるようにする。
    pub const fn config_key(self) -> &'static str {
        self.extension()
    }

    /// 設定文字列から復元する。未知の値は `None`（呼び出し側が既定へフォールバックする）。
    ///
    /// 設定側が `Option<String>` で持つのは、未知の値で `AppConfig` 全体のデシリアライズが
    /// 失敗して**設定がまるごと既定へ戻る**のを避けるため（`ConfigRepository::load` は
    /// 変換失敗時に `AppConfig::default()` へ落ちる）。
    pub fn from_config_key(key: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|f| f.config_key() == key)
    }

    /// ファイル名の拡張子から形式を判定する。大文字小文字は区別しない。
    ///
    /// `.tar.gz` と `.tar` のように一方が他方の接尾辞になる組み合わせがあるため、
    /// **一致した中で最も長い拡張子**を採る。`foo.tar.gz` は `.tar` では終わらないので
    /// 現在の一覧では実際には競合しないが、`.gz` 単体を将来足したときに黙って壊れないよう
    /// 長さで決めておく。
    pub fn from_file_name(name: &str) -> Option<Self> {
        let lower = name.to_lowercase();
        Self::ALL
            .iter()
            .copied()
            .filter(|f| {
                let suffix = format!(".{}", f.extension());
                // 拡張子だけのファイル名（`.zip`）は「名前が空」なので形式とみなさない。
                lower.len() > suffix.len() && lower.ends_with(&suffix)
            })
            .max_by_key(|f| f.extension().len())
    }

    /// `name` の拡張子を `self` のものへ置き換える。
    ///
    /// 既知の作成可能形式の拡張子で終わっているときだけ剥がし、それ以外は末尾へ足す。
    /// `report.2026` のような「拡張子に見えるが形式ではない」末尾を削らないための規則で、
    /// 形式コンボの選択変更で名前欄を書き換えるときに使う。
    /// 圧縮ダイアログの確定時に、実際に使う形式を決める（#866）。
    ///
    /// 入力された名前の拡張子が既知の作成可能形式なら**そちらを優先**する。コンボを触らずに
    /// 名前欄へ直接 `backup.7z` と打つ操作を素直に通すため。名前が形式を名乗っていないとき
    /// （`backup.old` / 拡張子なし）だけコンボの選択を使う。
    ///
    /// コンボを変えると名前欄の拡張子も追従するので、通常はこの 2 つが食い違わない。
    /// 食い違うのは手入力したときだけで、そのときはユーザーが最後に書いた拡張子が意図に近い。
    pub fn resolve_for_name(name: &str, chosen: ArchiveFormat) -> ArchiveFormat {
        Self::from_file_name(name).unwrap_or(chosen)
    }

    pub fn replace_extension(self, name: &str) -> String {
        let stem = match Self::from_file_name(name) {
            Some(current) => &name[..name.len() - current.extension().len() - 1],
            None => name,
        };
        format!("{}.{}", stem, self.extension())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_formats_have_unique_extensions_and_labels() {
        for (i, a) in ArchiveFormat::ALL.iter().enumerate() {
            for b in &ArchiveFormat::ALL[i + 1..] {
                assert_ne!(
                    a.extension(),
                    b.extension(),
                    "{a:?} と {b:?} の拡張子が重複"
                );
                assert_ne!(a.label(), b.label(), "{a:?} と {b:?} のラベルが重複");
            }
        }
    }

    #[test]
    fn extension_never_carries_a_leading_dot() {
        for f in ArchiveFormat::ALL {
            assert!(
                !f.extension().starts_with('.'),
                "{f:?}: 拡張子は先頭の `.` を含まない規約"
            );
        }
    }

    #[test]
    fn config_key_round_trips_for_every_format() {
        for f in ArchiveFormat::ALL {
            assert_eq!(
                ArchiveFormat::from_config_key(f.config_key()),
                Some(*f),
                "{f:?}: config_key の往復に失敗"
            );
        }
    }

    #[test]
    fn unknown_config_key_falls_back_to_none() {
        assert_eq!(ArchiveFormat::from_config_key("rar"), None);
        assert_eq!(ArchiveFormat::from_config_key(""), None);
        assert_eq!(ArchiveFormat::from_config_key("ZIP"), None, "大文字は別値");
    }

    #[test]
    fn from_file_name_detects_every_format() {
        for f in ArchiveFormat::ALL {
            let name = format!("archive.{}", f.extension());
            assert_eq!(
                ArchiveFormat::from_file_name(&name),
                Some(*f),
                "{name}: 形式を判定できない"
            );
            assert_eq!(
                ArchiveFormat::from_file_name(&name.to_uppercase()),
                Some(*f),
                "{name}: 大文字でも同じ形式になるべき"
            );
        }
    }

    #[test]
    fn from_file_name_prefers_the_longest_extension() {
        // `.tar.gz` を `.tar` や（将来足しうる）`.gz` に取られない。
        assert_eq!(
            ArchiveFormat::from_file_name("backup.tar.gz"),
            Some(ArchiveFormat::TarGz)
        );
        assert_eq!(
            ArchiveFormat::from_file_name("backup.tar"),
            Some(ArchiveFormat::Tar)
        );
    }

    #[test]
    fn from_file_name_rejects_non_archive_names() {
        assert_eq!(ArchiveFormat::from_file_name("readme.txt"), None);
        assert_eq!(ArchiveFormat::from_file_name("archive"), None);
        // 拡張子だけの名前は「名前が空」なので形式扱いしない。
        assert_eq!(ArchiveFormat::from_file_name(".zip"), None);
        // 区切りの `.` が無ければ拡張子ではない。
        assert_eq!(ArchiveFormat::from_file_name("myzip"), None);
    }

    #[test]
    fn replace_extension_swaps_between_every_pair() {
        for from in ArchiveFormat::ALL {
            let name = format!("data.{}", from.extension());
            for to in ArchiveFormat::ALL {
                assert_eq!(
                    to.replace_extension(&name),
                    format!("data.{}", to.extension()),
                    "{from:?} → {to:?} の置換に失敗"
                );
            }
        }
    }

    #[test]
    fn replace_extension_appends_when_the_suffix_is_not_a_known_format() {
        assert_eq!(
            ArchiveFormat::Zip.replace_extension("report.2026"),
            "report.2026.zip",
            "形式でない末尾は削らない"
        );
        assert_eq!(
            ArchiveFormat::Zip.replace_extension("archive"),
            "archive.zip"
        );
        assert_eq!(
            ArchiveFormat::SevenZ.replace_extension("photo.jpg"),
            "photo.jpg.7z"
        );
    }

    #[test]
    fn default_is_zip() {
        assert_eq!(ArchiveFormat::default(), ArchiveFormat::Zip);
    }

    #[test]
    fn resolve_for_name_prefers_the_typed_extension() {
        // コンボは ZIP のまま、名前欄に `.7z` と打った場合。
        assert_eq!(
            ArchiveFormat::resolve_for_name("backup.7z", ArchiveFormat::Zip),
            ArchiveFormat::SevenZ
        );
        assert_eq!(
            ArchiveFormat::resolve_for_name("backup.tar.zst", ArchiveFormat::Zip),
            ArchiveFormat::TarZst
        );
    }

    #[test]
    fn resolve_for_name_falls_back_to_the_combo_selection() {
        for chosen in ArchiveFormat::ALL {
            // 形式を名乗らない名前ではコンボの選択がそのまま通る。
            assert_eq!(
                ArchiveFormat::resolve_for_name("backup.old", *chosen),
                *chosen
            );
            assert_eq!(ArchiveFormat::resolve_for_name("backup", *chosen), *chosen);
        }
    }

    /// コンボを操作した直後の名前（`replace_extension` の結果）を `resolve_for_name` へ
    /// 通すと、必ずそのコンボの形式へ戻る。UI の 2 つの入力が定常状態で矛盾しないことの確認。
    #[test]
    fn replace_extension_and_resolve_for_name_agree() {
        for chosen in ArchiveFormat::ALL {
            for start in ArchiveFormat::ALL {
                let name = chosen.replace_extension(&format!("data.{}", start.extension()));
                assert_eq!(
                    ArchiveFormat::resolve_for_name(&name, *chosen),
                    *chosen,
                    "{start:?} → {chosen:?}: 名前 {name} が選択と食い違う"
                );
            }
        }
    }
}
