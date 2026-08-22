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

    /// この形式で選べる圧縮レベル（#1454）。**強い順ではなく弱い順**（`ALL` の宣言順）で、
    /// UI のドロップダウンはこの並びをそのまま出す。空を返す形式ではレベルを選べない。
    ///
    /// ワイルドカードを使わない網羅 `match` にしてあるので、形式を 1 つ足すとここで必ず
    /// 「どのレベルを出すか」の判断を迫られる。
    ///
    /// 3 通りに分かれる理由は形式ごとの事情そのものである。
    ///
    /// - **ZIP / 7z は 6 段階**。無圧縮を「格納」（ZIP は `Stored`、7z は `COPY`）として
    ///   本当に表現できる。
    /// - **tar + 圧縮の 4 形式は無圧縮を除いた 5 段階**。ここでの「無圧縮」は
    ///   *tar をそのまま置く*ことに他ならず、それは **TAR 形式を選ぶこと**で得られる。
    ///   同じことを 2 通りに書けるようにすると、`.tar.gz` という名前の中身が tar と
    ///   区別できない書庫を作れてしまう。
    /// - **TAR は空**。器だけで圧縮を持たないので、レベルという概念が無い（UI では欄ごと
    ///   無効化する）。
    pub const fn compression_levels(self) -> &'static [CompressionLevel] {
        match self {
            ArchiveFormat::Zip | ArchiveFormat::SevenZ => CompressionLevel::ALL,
            ArchiveFormat::TarGz
            | ArchiveFormat::TarBz2
            | ArchiveFormat::TarXz
            | ArchiveFormat::TarZst => CompressionLevel::WITHOUT_STORE,
            ArchiveFormat::Tar => &[],
        }
    }

    /// この形式で `level` をそのまま選べるか（[`compression_levels`](Self::compression_levels)
    /// に含まれるか）。
    pub fn offers_level(self, level: CompressionLevel) -> bool {
        self.compression_levels().contains(&level)
    }

    /// この形式で選べるレベルのうち `level` に最も近いもの。選べるレベルが無い形式では `None`。
    ///
    /// 形式を変えたときに、それまで選んでいたレベルを**できるだけ保つ**ために使う
    /// （`.zip` で「無圧縮」を選んでから `.tar.gz` へ切り替えたら「最速」になる）。
    /// 距離は宣言順（弱い順）の添字差で測る。
    pub fn nearest_level(self, level: CompressionLevel) -> Option<CompressionLevel> {
        let target = level.order();
        self.compression_levels()
            .iter()
            .copied()
            .min_by_key(|candidate| candidate.order().abs_diff(target))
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

/// 圧縮レベルの一覧・設定キー・ラベルのキーを **1 か所** から生成する（#1454）。
///
/// 理由は `archive_formats!` と同じ——`ALL` を別に書くと、レベルを足したときに片方だけ
/// 更新しても型検査を通ってしまう。並びは**弱い順**（先頭が無圧縮、末尾が最高圧縮）で、
/// [`CompressionLevel::order`] と「近いレベル」の計算がこの順序に依存する。
macro_rules! compression_levels {
    ($( $variant:ident => $key:literal, $label_key:literal );* $(;)?) => {
        /// 圧縮の強さ（#1454）。**どの形式でも同じ 6 段階**で、実際の数値への読み替えは
        /// 書き出し側（`infrastructure::local_filesystem::archive`）が形式ごとに行う。
        ///
        /// クレートごとの生の数値（gzip の 0-9・zstd の 1-22 …）をそのまま運ばないのは、
        /// 範囲も既定値も形式ごとにばらばらで、UI から運ぶ 1 つの値としては意味が定まらない
        /// ため。段階だけを運び、読み替えを 1 か所に集める。
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum CompressionLevel {
            $( #[doc = $label_key] $variant, )*
        }

        impl CompressionLevel {
            /// 全レベル（**弱い順**）。UI のドロップダウンもこの順で並べる。
            pub const ALL: &'static [CompressionLevel] = &[ $( CompressionLevel::$variant, )* ];

            /// 設定ファイルへ保存する文字列。
            pub const fn config_key(self) -> &'static str {
                match self { $( CompressionLevel::$variant => $key, )* }
            }

            /// 表示名の i18n キー。形式名（[`ArchiveFormat::label`]）と違い固有名詞ではないので
            /// 翻訳する。解決は表示側（`i18n::tr`）が行い、ここではキーだけを返す。
            pub const fn label_key(self) -> &'static str {
                match self { $( CompressionLevel::$variant => $label_key, )* }
            }
        }
    };
}

compression_levels! {
    Store   => "store",   "op-compress-level-store";
    Fastest => "fastest", "op-compress-level-fastest";
    Fast    => "fast",    "op-compress-level-fast";
    Normal  => "normal",  "op-compress-level-normal";
    Good    => "good",    "op-compress-level-good";
    Best    => "best",    "op-compress-level-best";
}

impl Default for CompressionLevel {
    /// 既定は「標準」。#1454 以前は各クレートの既定に任せていたので、その位置に最も近い。
    fn default() -> Self {
        CompressionLevel::Normal
    }
}

impl CompressionLevel {
    /// 無圧縮を除いた全レベル。tar + 圧縮の形式が出す選択肢
    /// （[`ArchiveFormat::compression_levels`] を参照）。
    ///
    /// `ALL` から導かず並べ直しているのは const で絞り込めないため。取り残されないよう
    /// 「`ALL` から `Store` を除いたものと一致する」ことをテストで縛ってある。
    pub const WITHOUT_STORE: &'static [CompressionLevel] = &[
        CompressionLevel::Fastest,
        CompressionLevel::Fast,
        CompressionLevel::Normal,
        CompressionLevel::Good,
        CompressionLevel::Best,
    ];

    /// 設定文字列から復元する。未知の値は `None`（呼び出し側が既定へフォールバックする）。
    /// 文字列で持つ理由は [`ArchiveFormat::from_config_key`] と同じ。
    pub fn from_config_key(key: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|l| l.config_key() == key)
    }

    /// 弱い順の位置。0 が無圧縮で、大きいほど強い。段階どうしの距離を測るのに使う。
    pub fn order(self) -> usize {
        Self::ALL
            .iter()
            .position(|l| *l == self)
            .expect("CompressionLevel::ALL は全バリアントを含む（マクロが生成している）")
    }
}

/// 書庫を 1 つ作るときの指定をまとめたもの（#866 の形式 + #1650 のパスワード
/// + #1454 の圧縮レベル）。
///
/// 形式だけを引数で運んでいたのを束ねたのは、圧縮ダイアログへ載る指定が増えるため。増える
/// たびに
/// [`compress_items`](crate::domain::file_system::CompressibleFileSystem::compress_items) の
/// 引数を足すと、UI からジョブまでの 5 層すべての呼び出しを書き換えることになる
/// （#1454 の圧縮レベルは実際にここへ足すだけで済んだ）。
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
    /// 圧縮の強さ（#1454）。**形式が選択肢として出さないレベルもここへ入りうる**——
    /// 名前欄へ直接打った拡張子は形式コンボより優先される（[`ArchiveFormat::resolve_for_name`]）
    /// ので、`.zip` で「無圧縮」を選んでから名前を `backup.tar.bz2` に打ち替える経路が残る。
    /// 鍵（[`ArchiveFormat::supports_password`]）と違って**この食い違いに実害が無い**
    /// ——利用者の期待より強く圧縮されるだけで、意図しない平文の書庫のような事故にならない
    /// ——ので、拒否せず書き出し側が形式ごとに読み替える（そこは全レベルを網羅した `match`）。
    level: CompressionLevel,
}

impl CompressOptions {
    /// 形式・鍵・圧縮レベルから作る。鍵に対応しない形式へ鍵を渡すと
    /// [`AppError::ArchivePasswordUnsupportedFormat`] で失敗する。
    pub fn new(
        format: ArchiveFormat,
        password: Option<String>,
        level: CompressionLevel,
    ) -> Result<Self, AppError> {
        let password = password.filter(|p| !p.is_empty());
        if password.is_some() && !format.supports_password() {
            return Err(AppError::ArchivePasswordUnsupportedFormat(
                format.label().to_string(),
            ));
        }
        Ok(Self {
            format,
            password,
            level,
        })
    }

    /// 鍵なし・標準レベルで作る。形式だけを指定していた #866 当時と同じ指定。
    pub const fn plain(format: ArchiveFormat) -> Self {
        Self {
            format,
            password: None,
            level: CompressionLevel::Normal,
        }
    }

    pub const fn format(&self) -> ArchiveFormat {
        self.format
    }

    /// 圧縮の強さ。形式ごとの数値への読み替えは書き出し側が行う。
    pub const fn level(&self) -> CompressionLevel {
        self.level
    }

    /// 書庫へ掛ける鍵。`None` なら暗号化しない。
    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }
}

/// 書庫を 1 つ展開するときの指定をまとめたもの（#1364）。
///
/// [`CompressOptions`] と対になる器で、束ねる理由も同じ——展開ダイアログへ載る指定が増える
/// たびに [`extract_items`](crate::domain::file_system::CompressibleFileSystem::extract_items)
/// の引数を足すと、UI からジョブまでの層すべての呼び出しを書き換えることになる。
///
/// 作成側と違って**不正な組み合わせが無い**ので、素の [`Default`] と公開フィールドで足りる。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtractOptions {
    /// 書庫の中身が単一のフォルダーだけなら、その 1 階層を剥がして展開先直下へ広げる（#1364）。
    ///
    /// 偽なら書庫が持つ名前をそのまま使う（従来の挙動）。**どの書庫で剥がせるかの判定は展開側**
    /// が持つ——ここは利用者の意思だけを運ぶ。
    pub skip_single_root: bool,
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

/// 個別圧縮モードで、選択項目それぞれに与えるアーカイブ名を決める（#1478）。
///
/// 1 項目 = 1 書庫にするとき、名前は各項目名から拡張子を除いた部分で作る
/// （`report.txt` → `report.zip`、フォルダー `sub` → `sub.zip`）。基底の組み立て方は、
/// 既定名（[`default_archive_name`]）が先頭項目に対して行うのと同じ規則である。
///
/// **避ける相手は選択項目だけでは足りない。** ここで作る名前どうしも衝突しうる——`a.zip` と
/// `a.txt` を選んで ZIP で個別に固めると、素朴に組めば両方が `a~1.zip` になり、後の書き出しが
/// 先に作った書庫を truncate して消す（宛先＝入力と同じ事故が、選択項目ではなく**このモードが
/// 自分で作った出力**との間で起きる形）。決めた名前をそのまま次の呼び出しの「塞がっている
/// 名前」へ畳み込み、全体で一意にする。
///
/// 戻り値は入力と同じ順序・同じ長さ。実在するかどうかは見ない——同名のファイルが既にある
/// 場合の扱いは単一モードと同じくジョブ側の責任である。
pub fn separate_archive_names(
    item_names: &[String],
    format: ArchiveFormat,
    case: NameEquivalence,
) -> Vec<String> {
    // 選択項目に加えて、**ここまでに決めた出力名**も塞がっている扱いにする。
    let mut taken: Vec<String> = item_names.to_vec();
    let mut names = Vec::with_capacity(item_names.len());
    for item in item_names {
        let stem = std::path::Path::new(item)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| item.clone());
        let name = default_archive_name(&stem, format, &taken, case);
        taken.push(name.clone());
        names.push(name);
    }
    names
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

    /// 個別圧縮の名前は各項目の拡張子を除いた部分から作る（#1478）。
    #[test]
    fn separate_archive_names_are_built_from_each_item() {
        let items = vec![
            "report.txt".to_string(),
            "sub".to_string(),
            "notes.tar.gz".to_string(),
        ];
        assert_eq!(
            separate_archive_names(&items, ArchiveFormat::Zip, NameEquivalence::IgnoreCase),
            vec![
                "report.zip".to_string(),
                "sub.zip".to_string(),
                // 既定名と同じ `file_stem` の規則なので、二重拡張子は最後の 1 つだけ落ちる。
                "notes.tar.zip".to_string(),
            ]
        );
    }

    /// 出力名が**選択項目のどれとも**衝突しない（#1478）。
    ///
    /// `backup.zip` を選んで個別に ZIP へ固めると、素直に組めば宛先が入力自身になる。
    /// 単一モードの既定名と同じ理由でここでも避ける必要がある——通すと書き出しが走査より
    /// 先に宛先を truncate し、選んだ書庫の中身が消える。
    ///
    /// 基底が同じ 2 項目（`backup.txt` と `backup.<ext>`）を並べてあるのは、**複合拡張子の
    /// 形式では自己衝突が原理的に起きない**ため。`file_stem` は最後の 1 つしか落とさないので
    /// `backup.tar.gz` の基底は `backup.tar` で、出力は `backup.tar.tar.gz` になる。
    /// 衝突を全形式で作るには、基底 `backup` を持つ別の項目が要る。
    #[test]
    fn separate_archive_names_never_collide_with_the_selection() {
        for format in ArchiveFormat::ALL {
            let ext = format.extension();
            let items = vec!["backup.txt".to_string(), format!("backup.{ext}")];
            let names = separate_archive_names(&items, *format, NameEquivalence::IgnoreCase);

            assert_eq!(
                names[0],
                format!("backup~1.{ext}"),
                "{format:?}: 出力が選択項目 backup.{ext} と同名になってはいけない"
            );
            for name in &names {
                assert!(
                    !items.iter().any(|s| s.eq_ignore_ascii_case(name)),
                    "{format:?}: 出力 {name} が選択項目と衝突している"
                );
            }
            assert_ne!(names[0], names[1], "{format:?}: 出力どうしも重ねない");
        }
    }

    /// 出力名どうしも衝突しない（#1478）。
    ///
    /// `a.zip` と `a.txt` はどちらも基底が `a` なので、避ける相手を選択項目だけにすると
    /// **両方が `a~1.zip`** になる。2 本目のジョブが 1 本目の作った書庫を truncate して
    /// 上書きするため、利用者から見ると「2 つ選んだのに 1 つしかできない」になる。
    #[test]
    fn separate_archive_names_are_unique_among_themselves() {
        let items = vec!["a.zip".to_string(), "a.txt".to_string()];
        let names = separate_archive_names(&items, ArchiveFormat::Zip, NameEquivalence::IgnoreCase);
        assert_eq!(
            names,
            vec!["a~1.zip".to_string(), "a~2.zip".to_string()],
            "同じ基底の項目が並ぶと出力名が重なってはいけない"
        );
    }

    /// 出力名どうしの衝突判定も FS の名前規則に従う（#1478）。
    ///
    /// Windows ローカル（`IgnoreCase`）では `A.ZIP` と `a.zip` が同じ 1 つのファイルを指すので、
    /// 大小だけ違う基底を別物と見ると片方が消える。
    #[test]
    fn separate_archive_names_follow_the_filesystem_name_rule() {
        let items = vec!["A.TXT".to_string(), "a.md".to_string()];
        let names = separate_archive_names(&items, ArchiveFormat::Zip, NameEquivalence::IgnoreCase);
        assert_eq!(names, vec!["A.zip".to_string(), "a~1.zip".to_string()]);

        // 区別する FS（`sftp://` など）では両方が素の名前のまま共存できる。
        let names = separate_archive_names(&items, ArchiveFormat::Zip, NameEquivalence::Exact);
        assert_eq!(names, vec!["A.zip".to_string(), "a.zip".to_string()]);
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

    /// `WITHOUT_STORE` は「`ALL` から無圧縮を除いたもの」でなければならない（#1454）。
    ///
    /// const では絞り込めないので手で並べてある。レベルを 1 つ足したときに片方だけ更新すると、
    /// tar 系のドロップダウンからその段階が黙って消える（あるいは無圧縮が復活する）。
    #[test]
    fn levels_without_store_are_all_levels_minus_store() {
        let derived: Vec<CompressionLevel> = CompressionLevel::ALL
            .iter()
            .copied()
            .filter(|level| *level != CompressionLevel::Store)
            .collect();
        assert_eq!(CompressionLevel::WITHOUT_STORE, derived);
    }

    /// 段階名も設定キーも重複しない。設定キーが重なると
    /// [`CompressionLevel::from_config_key`] が宣言順に依存して復元する。
    #[test]
    fn all_levels_have_unique_config_keys_and_label_keys() {
        for (i, a) in CompressionLevel::ALL.iter().enumerate() {
            for b in &CompressionLevel::ALL[i + 1..] {
                assert_ne!(
                    a.config_key(),
                    b.config_key(),
                    "{a:?} と {b:?} の設定キーが重複"
                );
                assert_ne!(
                    a.label_key(),
                    b.label_key(),
                    "{a:?} と {b:?} のラベルキーが重複"
                );
            }
        }
    }

    /// 設定キーは往復する（#1454）。未知の値は `None`（呼び出し側が既定へ倒す）。
    #[test]
    fn level_config_keys_round_trip() {
        for level in CompressionLevel::ALL {
            assert_eq!(
                CompressionLevel::from_config_key(level.config_key()),
                Some(*level)
            );
        }
        assert_eq!(CompressionLevel::from_config_key("ultra"), None);
        assert_eq!(CompressionLevel::from_config_key(""), None);
    }

    /// `order` は宣言順（弱い順）で、無圧縮が先頭・最高圧縮が末尾。
    /// 「近いレベル」の計算がこの並びに依存する。
    #[test]
    fn level_order_follows_the_declaration_from_weakest_to_strongest() {
        let orders: Vec<usize> = CompressionLevel::ALL.iter().map(|l| l.order()).collect();
        assert_eq!(orders, (0..CompressionLevel::ALL.len()).collect::<Vec<_>>());
        assert_eq!(CompressionLevel::Store.order(), 0);
        assert!(CompressionLevel::Best.order() > CompressionLevel::Good.order());
    }

    /// 形式ごとの選択肢は 3 通りに分かれる（#1454）。`compression_levels` はワイルドカード
    /// 無しの網羅 `match` なので形式を足すとコンパイルが通らなくなるが、この検査は
    /// **どちらへ倒したか**を明示的に固定する側（`only_zip_and_7z_support_passwords` と同じ対）。
    #[test]
    fn compression_levels_are_offered_per_format() {
        for format in ArchiveFormat::ALL {
            let expected: &[CompressionLevel] = match format {
                ArchiveFormat::Zip | ArchiveFormat::SevenZ => CompressionLevel::ALL,
                ArchiveFormat::Tar => &[],
                _ => CompressionLevel::WITHOUT_STORE,
            };
            assert_eq!(format.compression_levels(), expected, "{format:?} の選択肢");
        }

        // 無圧縮を出すのは「格納」を本当に表せる形式だけ。
        let with_store: Vec<ArchiveFormat> = ArchiveFormat::ALL
            .iter()
            .copied()
            .filter(|f| f.offers_level(CompressionLevel::Store))
            .collect();
        assert_eq!(with_store, vec![ArchiveFormat::Zip, ArchiveFormat::SevenZ]);
    }

    /// **既定のレベルはどの圧縮形式でもそのまま選べる。** ここが崩れると、圧縮ダイアログを
    /// 開いた瞬間に選択が別の段階へ寄る（利用者は何も触っていないのに）。
    #[test]
    fn the_default_level_is_offered_by_every_format_that_compresses() {
        for format in ArchiveFormat::ALL
            .iter()
            .filter(|f| !f.compression_levels().is_empty())
        {
            assert!(
                format.offers_level(CompressionLevel::default()),
                "{format:?} が既定のレベルを出さない"
            );
        }
    }

    /// 形式を変えたときの寄せ先（#1454）。選べるなら動かさず、選べないなら最も近い段階へ。
    #[test]
    fn nearest_level_keeps_the_choice_when_it_is_offered() {
        for format in ArchiveFormat::ALL {
            for level in CompressionLevel::ALL {
                let nearest = format.nearest_level(*level);
                if format.compression_levels().is_empty() {
                    assert_eq!(nearest, None, "{format:?} はレベルを持たない");
                    continue;
                }
                let nearest = nearest.unwrap_or_else(|| panic!("{format:?} は寄せ先を持つべき"));
                assert!(
                    format.offers_level(nearest),
                    "{format:?}: 寄せた先 {nearest:?} が選択肢に無い"
                );
                if format.offers_level(*level) {
                    assert_eq!(nearest, *level, "{format:?}: 選べるレベルは動かさない");
                }
            }
        }

        // tar 系で無圧縮を指定したときだけ寄る。寄り先は最も近い「最速」。
        assert_eq!(
            ArchiveFormat::TarGz.nearest_level(CompressionLevel::Store),
            Some(CompressionLevel::Fastest)
        );
        assert_eq!(
            ArchiveFormat::TarBz2.nearest_level(CompressionLevel::Best),
            Some(CompressionLevel::Best)
        );
    }

    /// 圧縮レベルは `CompressOptions` にそのまま入る。鍵と違い、形式が出さないレベルでも
    /// 拒否しない（実害が無く、書き出し側が形式ごとに読み替える）。
    #[test]
    fn compress_options_carries_the_level_even_when_the_format_does_not_offer_it() {
        for format in ArchiveFormat::ALL {
            for level in CompressionLevel::ALL {
                let options = CompressOptions::new(*format, None, *level)
                    .unwrap_or_else(|_| panic!("{format:?}/{level:?}: 鍵なしなら作れるべき"));
                assert_eq!(options.level(), *level);
            }
        }
    }

    /// `plain` は「鍵なし・既定のレベル」。`const fn` なので `Default` を呼べず値を直接
    /// 書いてあり、既定を変えたときに取り残されうる。
    #[test]
    fn plain_options_use_the_default_level() {
        assert_eq!(CompressionLevel::default(), CompressionLevel::Normal);
        assert_eq!(
            CompressOptions::plain(ArchiveFormat::Zip).level(),
            CompressionLevel::default()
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
            let options = CompressOptions::new(
                *format,
                Some("hunter2".to_string()),
                CompressionLevel::default(),
            )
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
            let err = CompressOptions::new(
                *format,
                Some("hunter2".to_string()),
                CompressionLevel::default(),
            )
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
            let options =
                CompressOptions::new(*format, Some(String::new()), CompressionLevel::default())
                    .unwrap_or_else(|_| panic!("{format:?}: 空欄で拒否してはいけない"));
            assert_eq!(options.password(), None);

            let omitted = CompressOptions::new(*format, None, CompressionLevel::default()).unwrap();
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
