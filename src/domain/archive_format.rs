//! 作成できるアーカイブ形式（#866）。
//!
//! 閲覧（`ArchiveProvider`）は形式ごとに独立したプロバイダーを持ち、「どの形式か」は
//! 「どのプロバイダーが `supports()` を返したか」でしか表現されていない。作成側は
//! 逆に、UI で選ばれた形式をジョブまで運ぶ必要があるため、ここで**形式そのものを表す型**
//! を定義する。読み側の拡張子リストとは目的が違う（あちらは「開けるか」、こちらは
//! 「書けるか」）ので統合しない。実際、閲覧できる `.rar` / `.iso` / `.lzh` などは
//! 書き込み手段が無くここには載らない。

use crate::domain::error::AppError;
use crate::domain::file_system::NameEquivalence;

/// 形式の一覧・拡張子・表示ラベルを **1 か所** から生成する。
///
/// `ALL` と `extension()` / `label()` を別々に書くと、形式を足したときに片方だけ更新して
/// も型検査を通ってしまう（`ALL` は単なる配列リテラルなので網羅を強制できない）。マクロで
/// 同じ定義から展開することで、ここに 1 行足せば一覧・拡張子・ラベル・それらを回す
/// テストがすべて追随する。
///
/// `| "別名"` を続けると**判定にだけ使う別名拡張子**になる（`.tar.gz` に対する `.tgz` など）。
/// 作成時に付ける名前と形式コンボの表示は常に主拡張子（先頭）で、別名は
/// [`from_file_name`](ArchiveFormat::from_file_name) の入力側だけに効く。
macro_rules! archive_formats {
    ($( $variant:ident => $ext:literal $(| $alias:literal)* , $label:literal );* $(;)?) => {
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

            /// この形式として受け付ける拡張子すべて。**先頭が主拡張子**で、以降は別名。
            pub const fn extensions(self) -> &'static [&'static str] {
                match self { $( ArchiveFormat::$variant => &[$ext $(, $alias)*], )* }
            }

            /// 形式選択コンボボックスに出す表示名。形式名は固有名詞なので翻訳しない。
            pub const fn label(self) -> &'static str {
                match self { $( ArchiveFormat::$variant => $label, )* }
            }
        }
    };
}

// 別名は**閲覧側プロバイダーが引き受ける綴りだけ**を載せる（`tar_provider` の
// `supported_extensions` と同じ集合）。片側にしか無い綴りを足すと「作れるのに開けない」
// あるいはその逆が生まれる。`.tar.zst` に別名が無いのは閲覧側に `.tzst` が無いため。
archive_formats! {
    Zip    => "zip",               "ZIP (.zip)";
    SevenZ => "7z",                "7z (.7z)";
    Tar    => "tar",               "TAR (.tar)";
    TarGz  => "tar.gz"  | "tgz",   "TAR + gzip (.tar.gz)";
    TarBz2 => "tar.bz2" | "tbz2",  "TAR + bzip2 (.tar.bz2)";
    TarXz  => "tar.xz"  | "txz",   "TAR + xz (.tar.xz)";
    TarZst => "tar.zst",           "TAR + zstd (.tar.zst)";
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

    /// ファイル名の拡張子から形式と、**実際に一致した拡張子**を返す。大文字小文字は区別しない。
    ///
    /// `.tar.gz` と `.tar` のように一方が他方の接尾辞になる組み合わせがあるため、
    /// **一致した中で最も長い拡張子**を採る。`foo.tar.gz` は `.tar` では終わらないので
    /// 現在の一覧では実際には競合しないが、`.gz` 単体を将来足したときに黙って壊れないよう
    /// 長さで決めておく。
    ///
    /// 主拡張子ではなく一致した綴りを返すのは、`data.tgz` のような別名から
    /// [`replace_extension`](Self::replace_extension) が剥がす長さを決めるため。主拡張子の
    /// 長さ（`tar.gz` = 6）で切ると別名（`tgz` = 3）では名前本体まで削れる。
    pub fn matched_extension(name: &str) -> Option<(Self, &'static str)> {
        let lower = name.to_lowercase();
        Self::ALL
            .iter()
            .copied()
            .flat_map(|f| f.extensions().iter().map(move |ext| (f, *ext)))
            .filter(|(_, ext)| {
                let suffix = format!(".{ext}");
                // 拡張子だけのファイル名（`.zip`）は「名前が空」なので形式とみなさない。
                lower.len() > suffix.len() && lower.ends_with(&suffix)
            })
            .max_by_key(|(_, ext)| ext.len())
    }

    /// ファイル名の拡張子から形式を判定する。大文字小文字は区別しない。
    pub fn from_file_name(name: &str) -> Option<Self> {
        Self::matched_extension(name).map(|(format, _)| format)
    }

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

    /// この形式でパスワード付きの書庫を**作成**できるか（#1650）。
    ///
    /// ワイルドカードを使わない網羅 `match` にしてあるので、形式を 1 つ足すと
    /// ここで必ず可否の判断を迫られる。`true` を返す形式は
    /// [`compress_items`](crate::domain::file_system::CompressibleFileSystem::compress_items)
    /// が実際に暗号化して書ける形式と一致していなければならない
    /// （UI はこの述語だけを見てパスワード欄の可否を決めるため、片方だけ増えると
    /// 「入力できるのに平文で書かれる」か「対応しているのに入力できない」になる）。
    ///
    /// tar 系が `false` なのは実装の都合ではなく**形式そのものに暗号化が無い**ため。
    /// tar は書庫の器で、`.gz` / `.bz2` / `.xz` / `.zst` はいずれも圧縮のみを担う。
    pub const fn supports_password(self) -> bool {
        match self {
            // ZIP は AES-256、7z は AES-256（いずれも各クレートが持つ機能）。
            ArchiveFormat::Zip | ArchiveFormat::SevenZ => true,
            ArchiveFormat::Tar
            | ArchiveFormat::TarGz
            | ArchiveFormat::TarBz2
            | ArchiveFormat::TarXz
            | ArchiveFormat::TarZst => false,
        }
    }

    /// `name` の拡張子を `self` のものへ置き換える。
    ///
    /// 既知の作成可能形式の拡張子で終わっているときだけ剥がし、それ以外は末尾へ足す。
    /// `report.2026` のような「拡張子に見えるが形式ではない」末尾を削らないための規則で、
    /// 形式コンボの選択変更で名前欄を書き換えるときに使う。
    ///
    /// 剥がす長さは**一致した綴り**から決める。別名（`data.tgz`）を主拡張子の長さで切ると
    /// 名前本体まで削れる。付け直すのは常に主拡張子なので `data.tgz` → `data.tar.gz`。
    pub fn replace_extension(self, name: &str) -> String {
        let stem = match Self::matched_extension(name) {
            Some((_, matched)) => &name[..name.len() - matched.len() - 1],
            None => name,
        };
        format!("{}.{}", stem, self.extension())
    }
}

/// 書庫を 1 つ作るときの指定をまとめたもの（#866 の形式 + #1650 のパスワード）。
///
/// 形式だけを引数で運んでいたのを束ねたのは、圧縮ダイアログへ載る指定が今後も増えるため
/// （#1454 の圧縮レベル）。増えるたびに
/// [`compress_items`](crate::domain::file_system::CompressibleFileSystem::compress_items) の
/// 引数を足すと、UI からジョブまでの 5 層すべての呼び出しを書き換えることになる。
///
/// **不正な組み合わせを作れないようにしてある。** パスワードは
/// [`ArchiveFormat::supports_password`] が真の形式にしか付けられず、[`new`](Self::new) が
/// 唯一の作り方（`password` は非公開）。「検査を通す」ではなく「検査を通ったものしか
/// 存在しない」形にしないと、検査を呼び忘れた経路が黙って平文の書庫を書く。
///
/// [`Debug`] は実装しない（鍵がログへ落ちる経路を作らないため。#1397 と同じ規約）。
#[derive(Clone)]
pub struct CompressOptions {
    format: ArchiveFormat,
    /// 書庫全体に掛ける鍵。`None` は暗号化しない。**空文字は `None` へ正規化される**
    /// ——ダイアログのパスワード欄は既定で空なので、空を「長さ 0 の鍵」と解釈すると
    /// 何も入力しなかった利用者の書庫が暗号化されてしまう。
    password: Option<String>,
}

impl CompressOptions {
    /// 形式と鍵から作る。鍵に対応しない形式へ鍵を渡すと
    /// [`AppError::ArchivePasswordUnsupportedFormat`] で失敗する。
    pub fn new(format: ArchiveFormat, password: Option<String>) -> Result<Self, AppError> {
        let password = password.filter(|p| !p.is_empty());
        if password.is_some() && !format.supports_password() {
            return Err(AppError::ArchivePasswordUnsupportedFormat(
                format.label().to_string(),
            ));
        }
        Ok(Self { format, password })
    }

    /// 鍵なしで作る。形式だけを指定していた #866 当時と同じ指定。
    pub const fn plain(format: ArchiveFormat) -> Self {
        Self {
            format,
            password: None,
        }
    }

    pub const fn format(&self) -> ArchiveFormat {
        self.format
    }

    /// 書庫へ掛ける鍵。`None` なら暗号化しない。
    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }
}

/// 圧縮の既定アーカイブ名を決める（#866 / PR#1273 レビュー P1）。
///
/// 基本は `<base_stem>.<形式の拡張子>` だが、それが**選択項目のいずれかと同名になる**ときは
/// 拡張子の手前へ `~1` を挟んで避ける。
///
/// 避けないと実害が出る: `backup.7z` を選んだ状態で 7z を選ぶと既定名がその `backup.7z` 自身に
/// なる。書き出し側は走査より先に `File::create(dest)` で宛先を truncate するため、**そのまま
/// 確定すると入力書庫が空になってから読まれる**（＝中身が消える）。既定値のまま Enter を押す
/// のが最も自然な操作なので、既定値の側で衝突しないようにする。
///
/// 連番は**衝突しなくなるまで進める**。`backup.7z` と `backup~1.7z` を同時に選んでいると
/// `~1` も別の入力そのものになり、既定値のまま Enter が毎回拒否される（PR#1273 レビュー P2）。
///
/// これは「うっかり」を減らすだけで、保証は呼び出し側の宛先チェックが担う（手入力で同名を
/// 打つ経路が残るため）。`~N` は複製（`resolve_duplicate_name`）と同じ表記に揃えている。
pub fn default_archive_name(
    base_stem: &str,
    format: ArchiveFormat,
    selected_names: &[String],
    case: NameEquivalence,
) -> String {
    let ext = format.extension();
    let collides = |name: &str| {
        selected_names
            .iter()
            .any(|s| case.name_key(s) == case.name_key(name))
    };

    let plain = format!("{base_stem}.{ext}");
    if !collides(&plain) {
        return plain;
    }

    // 鳩の巣原理: 候補を選択件数 + 1 個ぶん試せば、必ず 1 つは空いている
    // （選択項目は高々 `selected_names.len()` 個しか塞げない）。`unwrap_or` は到達しない。
    (1..=selected_names.len() + 1)
        .map(|n| format!("{base_stem}~{n}.{ext}"))
        .find(|candidate| !collides(candidate))
        .unwrap_or(plain)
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
                for ext in a.extensions() {
                    assert!(
                        !b.extensions().contains(ext),
                        "{a:?} と {b:?} が拡張子 {ext} を取り合う（別名を含めて一意でないと \
                         from_file_name の判定が宣言順に依存する）"
                    );
                }
            }
        }
    }

    /// 主拡張子は必ず `extensions()` の先頭。別名を足したときにここが入れ替わると、
    /// 作成時に付く名前が黙って別名側になる。
    #[test]
    fn extensions_start_with_the_primary_extension() {
        for f in ArchiveFormat::ALL {
            assert_eq!(
                f.extensions().first().copied(),
                Some(f.extension()),
                "{f:?}: extensions() の先頭が主拡張子でない"
            );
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

    /// 別名拡張子（`.tgz` など）も同じ形式として判定される。宣言に別名を足せば自動で広がる。
    #[test]
    fn from_file_name_detects_alias_extensions() {
        let mut checked = 0;
        for f in ArchiveFormat::ALL {
            for alias in &f.extensions()[1..] {
                let name = format!("archive.{alias}");
                assert_eq!(
                    ArchiveFormat::from_file_name(&name),
                    Some(*f),
                    "{name}: 別名から形式を判定できない"
                );
                assert_eq!(
                    ArchiveFormat::from_file_name(&name.to_uppercase()),
                    Some(*f),
                    "{name}: 別名でも大文字小文字は区別しない"
                );
                checked += 1;
            }
        }
        assert!(
            checked > 0,
            "別名を持つ形式が 1 つも無い（この検査が空回りする）"
        );
    }

    /// 別名で終わる名前は、剥がす長さを**一致した綴り**から決める。主拡張子の長さで切ると
    /// `data.tgz`（別名 3 文字）から 6 文字削って名前本体を壊す。
    #[test]
    fn replace_extension_strips_the_matched_alias_not_the_primary() {
        for f in ArchiveFormat::ALL {
            for alias in &f.extensions()[1..] {
                let name = format!("data.{alias}");
                assert_eq!(
                    f.replace_extension(&name),
                    format!("data.{}", f.extension()),
                    "{name}: 別名から主拡張子へ正規化されるべき"
                );
                assert_eq!(
                    ArchiveFormat::Zip.replace_extension(&name),
                    "data.zip",
                    "{name}: 別名を剥がして別形式の拡張子を付けるべき"
                );
            }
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

    /// 既定名が選択項目と衝突しないこと。全形式で確かめる（形式を足すと自動で広がる）。
    ///
    /// 衝突したまま確定すると、書き出し側が読む前に宛先を truncate するので入力が消える。
    #[test]
    fn default_archive_name_avoids_colliding_with_the_selection() {
        for format in ArchiveFormat::ALL {
            let ext = format.extension();
            // 選択項目そのものが `backup.<ext>` ＝ 素直に組むと同名になるケース。
            let selected = vec![format!("backup.{ext}")];
            assert_eq!(
                default_archive_name("backup", *format, &selected, NameEquivalence::IgnoreCase),
                format!("backup~1.{ext}"),
                "{format:?}: 選択項目と同名の既定値を出してはいけない"
            );
        }
    }

    /// 衝突しないなら素直な名前のまま（`~1` を無条件に付けない）。
    #[test]
    fn default_archive_name_stays_plain_when_there_is_no_collision() {
        let selected = vec!["report.txt".to_string(), "sub".to_string()];
        assert_eq!(
            default_archive_name(
                "report",
                ArchiveFormat::Zip,
                &selected,
                NameEquivalence::IgnoreCase
            ),
            "report.zip"
        );
    }

    /// `~1` 自体が別の選択項目と衝突するなら、空くまで連番を進める（PR#1273 レビュー P2）。
    ///
    /// 進めないと `backup.7z` と `backup~1.7z` を同時に選んだとき、既定値のまま Enter が
    /// 宛先チェックに毎回弾かれ、「既定値の側で衝突を避ける」契約が成立しない。
    #[test]
    fn default_archive_name_advances_the_suffix_until_it_is_free() {
        for format in ArchiveFormat::ALL {
            let ext = format.extension();
            let selected = vec![format!("backup.{ext}"), format!("backup~1.{ext}")];
            assert_eq!(
                default_archive_name("backup", *format, &selected, NameEquivalence::IgnoreCase),
                format!("backup~2.{ext}"),
                "{format:?}: `~1` も選択項目なら `~2` へ進むべき"
            );
        }

        // 連続して埋まっていても空きまで進む。
        let selected: Vec<String> = ["backup.zip", "backup~1.zip", "backup~2.zip", "backup~3.zip"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            default_archive_name(
                "backup",
                ArchiveFormat::Zip,
                &selected,
                NameEquivalence::IgnoreCase
            ),
            "backup~4.zip"
        );
    }

    /// 選択件数 + 1 個ぶん試せば必ず空きがある（鳩の巣原理）ことを、全形式で
    /// 「返り値が選択項目のどれとも一致しない」形で固定する。
    #[test]
    fn default_archive_name_never_returns_a_selected_name() {
        for format in ArchiveFormat::ALL {
            let ext = format.extension();
            // 素の名前と `~1`..`~3` を全部埋めておく。
            let mut selected = vec![format!("backup.{ext}")];
            selected.extend((1..=3).map(|n| format!("backup~{n}.{ext}")));

            let name =
                default_archive_name("backup", *format, &selected, NameEquivalence::IgnoreCase);
            assert!(
                !selected.iter().any(|s| s.eq_ignore_ascii_case(&name)),
                "{format:?}: 既定名 {name} が選択項目と衝突している"
            );
        }
    }

    /// 衝突判定は FS の名前規則に従う。Windows ローカル（`IgnoreCase`）では大小違いも同名。
    #[test]
    fn default_archive_name_follows_the_filesystem_name_rule() {
        let selected = vec!["BACKUP.ZIP".to_string()];
        assert_eq!(
            default_archive_name(
                "backup",
                ArchiveFormat::Zip,
                &selected,
                NameEquivalence::IgnoreCase
            ),
            "backup~1.zip",
            "大小を区別しない FS では BACKUP.ZIP と backup.zip は同名"
        );
        assert_eq!(
            default_archive_name(
                "backup",
                ArchiveFormat::Zip,
                &selected,
                NameEquivalence::Exact
            ),
            "backup.zip",
            "区別する FS では別名なので避ける必要がない"
        );
    }

    /// パスワードを掛けられるのは ZIP と 7z だけ（#1650）。tar 系は形式そのものに暗号化が無い。
    ///
    /// `supports_password` はワイルドカード無しの網羅 `match` なので、形式を足すと
    /// **コンパイルが通らなくなる**。この検査は「どちらへ倒したか」を明示的に固定する側で、
    /// 増えた形式を暗黙に `false` へ流し込めないようにする対になっている。
    #[test]
    fn only_zip_and_7z_support_passwords() {
        let with_password: Vec<ArchiveFormat> = ArchiveFormat::ALL
            .iter()
            .copied()
            .filter(|f| f.supports_password())
            .collect();
        assert_eq!(
            with_password,
            vec![ArchiveFormat::Zip, ArchiveFormat::SevenZ]
        );
    }

    /// 鍵に対応する形式では、鍵がそのまま保たれる。
    #[test]
    fn compress_options_keeps_the_password_for_supported_formats() {
        for format in ArchiveFormat::ALL.iter().filter(|f| f.supports_password()) {
            let options = CompressOptions::new(*format, Some("hunter2".to_string()))
                .expect("鍵に対応する形式では作れるべき");
            assert_eq!(options.format(), *format);
            assert_eq!(options.password(), Some("hunter2"));
        }
    }

    /// **鍵に対応しない形式へ鍵を渡すと作れない。** ここを `Ok` にして呼び出し側の検査に
    /// 任せると、検査を呼び忘れた経路が黙って平文の書庫を書く。
    #[test]
    fn compress_options_rejects_a_password_on_formats_without_encryption() {
        for format in ArchiveFormat::ALL.iter().filter(|f| !f.supports_password()) {
            let err = CompressOptions::new(*format, Some("hunter2".to_string()))
                .err()
                .unwrap_or_else(|| panic!("{format:?}: 鍵付きで作れてはいけない"));
            assert!(
                matches!(err, AppError::ArchivePasswordUnsupportedFormat(ref label) if label == format.label()),
                "{format:?}: 形式ラベルを添えた専用のエラーであるべき（実際は {err:?}）"
            );
        }
    }

    /// **空文字は「鍵なし」**。ダイアログのパスワード欄は既定で空なので、ここを長さ 0 の鍵と
    /// 解釈すると、何も入力しなかった利用者の書庫まで暗号化されてしまう。tar 系でも
    /// 「空の鍵」で弾かれない（欄に触れずに tar を選ぶのは普通の操作）。
    #[test]
    fn compress_options_treats_an_empty_password_as_no_password() {
        for format in ArchiveFormat::ALL {
            let options = CompressOptions::new(*format, Some(String::new()))
                .unwrap_or_else(|_| panic!("{format:?}: 空欄で拒否してはいけない"));
            assert_eq!(options.password(), None);

            let omitted = CompressOptions::new(*format, None).unwrap();
            assert_eq!(omitted.password(), None);
            assert_eq!(CompressOptions::plain(*format).password(), None);
        }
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
