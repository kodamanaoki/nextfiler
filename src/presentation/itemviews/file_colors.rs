//! 拡張子別の色分け表示と隠しファイルの淡色表示（#865）、偽装名の警告色（#1372）、
//! 更新日時の経過時間による色分け（#1416）、属性による色分けと作成日時の経過時間による
//! 色分け（#1438）。
//!
//! 一覧の**名前**の文字色を拡張子グループ（実行 / 書庫 / 画像 / 動画 / 音声 / 文書）ごとに変える
//! （色が及ぶ範囲は renderer 側の責務。サイズ・種類・更新日時の列は既定色のまま）。
//! グループと拡張子の対応は [`FileTypeGroup`] が単一定義として持ち、ここは
//! 「グループ → テーマごとの色」だけを決める。
//!
//! # 仕組み
//!
//! 解決済みの色は [`FileColorTable`]（拡張子 → `COLORREF` の平坦なマップ）に事前展開し、
//! [`FileColorDecorator`] が `Arc<RwLock<_>>` 越しに読む。`RowDecorator::decorate` は
//! **可視行ごと・再描画ごと**に走るため、グループを 1 つずつ舐めて拡張子リストを線形探索する
//! ような実装にはしない（トレイトの doc が禁じている）。
//!
//! 表の再計算はテーマ再適用（`LayoutController::apply_theme_all`）に相乗りする。設定変更
//! （`AppMessage::SettingsChanged`）も同じ関数を通るので、フックはこの 1 か所で足りる。
//! モデルは `Arc` を共有しているだけなので、色が変わってもモデルを組み直す必要はない
//! （次の再描画で新しい色が出る）。
//!
//! # 偽装名の警告（#1372）
//!
//! 偽装を狙って組まれた名前（判定は [`domain::suspicious_name`]）は、拡張子グループの色を
//! **上書きして**警告色で描く。優先度を装飾器の並び順で表さず 1 つの [`RowDecorator`] の中で
//! 解決するのは、両者が同じ `ItemRoles::text_color` を奪い合うため——別々の装飾器にすると
//! 「警告が拡張子色より後」という不変条件が `RowDecorators::into_vec` の並びに埋もれ、
//! 並べ替えた瞬間に警告が静かに消える。
//!
//! 警告は拡張子別色分けの `enabled` から**独立**している（隠しファイルの淡色化と同じ）。
//! 装飾の好みで切った巻き添えに、誤実行を防ぐための表示まで黙ってはいけない。
//!
//! [`domain::suspicious_name`]: crate::domain::suspicious_name
//!
//! # 経過時間の色分け（#1416）
//!
//! 最終更新からの経過時間を 4 つの帯（[`AgeBand`]）に分け、**更新日時列**の文字色を帯ごとに
//! 変える。上の 2 つが名前列（[`ItemRoles::text_color`]）なのに対しこちらは
//! [`ItemRoles::modified_color`] を使うので、同じ行で両方が同時に出る——だから上の 2 つと違って
//! 優先度を決める必要が無く、[`RowDecorator`] の並び順にも依存しない。
//!
//! ここだけ**既定が無効**（オプトイン）。拡張子色は該当する種別だけ・警告は稀な名前だけに付くが、
//! 経過時間はどの行にも必ず 1 つ当てはまるので、既定で入れると一覧の見た目が全行変わる。
//!
//! 帯の判定は描画のたびに現在時刻から行う（色表には帯の**色**しか持たない）。表の側に
//! 「今」を畳み込むと、テーマも設定も変えずに開きっぱなしにしたウィンドウで時刻が凍る。
//!
//! [`ItemRoles::text_color`]: crate::application::item_model::ItemRoles::text_color
//! [`ItemRoles::modified_color`]: crate::application::item_model::ItemRoles::modified_color
//!
//! # 属性による色分け（#1438）
//!
//! 読み取り専用・システムといった属性（[`FileAttrKind`]）を持つ項目の**名前**を専用の色で描く。
//! 乗る列は名前列なので、拡張子グループの色・偽装名の警告と同じ [`ItemRoles::text_color`] を
//! 奪い合う。優先順位は **偽装名 > 属性 > 拡張子**で、警告と同じ理由から 1 つの
//! [`RowDecorator`] の中で解決する。属性が拡張子より上なのは、属性が**この項目 1 つの状態**を
//! 表すのに対し拡張子は**種別という集合**を表すからで、既定オフのこちらを入れたのは
//! 利用者自身だから——切り替えた本人が期待するのは「属性が見える」ことのほう。
//!
//! 規則は**順序付きの表**で、最初に当たった規則の色を採る。属性ごとに固定の色を持つ形に
//! しないのは、将来 #1474 の評価式基盤が入ったとき `attr = "readonly"` を `when = "<式>"` へ
//! 置き換えるだけで伸ばせるようにするため。
//!
//! **既定の 2 規則（読み取り専用・システム）は同じ 1 色を使う。** 名前列には既に 6 グループ +
//! 警告の 7 色相が乗っており、実測すると**どの既存色からも 40° 離せる色相は 1 本しか残って
//! いない**（最大の隙間は `Video` 32.6° と `Image` 137.6° の間の 105°）。属性ごとに色相を
//! 割ると、その 40°——`MIN_WARNING_HUE_DISTANCE` が警告色に課しているのと同じ門——を
//! 守れない。区別したい利用者は規則ごとに色を書けば分かれる。
//!
//! 隠し属性を既定の規則に入れないのは、既に淡色表示（`dim_hidden`）という別の表し方が
//! あるため（規則には書ける）。ディレクトリを丸ごと除外しないのは拡張子色分けとの違いで、
//! **属性はフォルダーにも意味がある**（システムフォルダー・隠しフォルダー・NTFS 圧縮/暗号化）。
//! ただし **`READONLY` だけはフォルダーで意味が違う**——詳細は
//! [`FileAttrKind::applies_to_dir`]。
//!
//! # 作成日時の経過時間の色分け（#1438）
//!
//! [`AgeBand`] の帯と色表を更新日時列と**そのまま共用**し、作成日時列（#1500）へ
//! [`ItemRoles::created_color`] として乗せる。色表を分けないのは、帯の色が
//! 「新しい＝暖色・古い＝寒色」という 1 つの意味を表すものだから——列ごとに別の色にすると、
//! 同じ「24 時間以内」が列によって違う色になって意味が崩れる。ロールを分けるのは逆に
//! 必須で、同じ行で更新と作成の帯が違うのは普通（作ってから何度も直したファイル）。
//!
//! こちらも**既定は無効**。作成日時列そのものが既定非表示（供給しない FS がある。#1748）
//! なので、有効にしても列を出すまでは何も変わらない。
//!
//! [`ItemRoles::created_color`]: crate::application::item_model::ItemRoles::created_color
//!
//! # ハイコントラスト
//!
//! ハイコントラスト時は表を空にし、色分けを一切行わない（#905 と同じ理由。コントラストを
//! 保証したい配色に、システムの想定外の色を混ぜない）。隠しファイルの淡色化も、偽装名の
//! 警告色も、経過時間の色分けも、属性の色分けも同様に止める（警告そのものを消すのではなく、
//! **色で伝えるのをやめる**——ハイコントラストは色ではなく形で区別する配色なので、色を足しても
//! 伝わらない）。

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

use windows::Win32::Foundation::COLORREF;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_ENCRYPTED,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
};

use crate::application::item_model::{ItemRoles, RowDecorator};
use crate::domain::config::AppConfig;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::file_type_group::FileTypeGroup;
use crate::domain::suspicious_name::suspicion;
use crate::presentation::theme::color_tokens::{ColorTokens, parse_hex_rgb, to_colorref};

/// グループごとの既定色（`0xRRGGBB`）。ライト/ダークの 2 面を 1 行で並べ、片方だけ足す事故を防ぐ。
///
/// 値はテーマ既定の下地（`layer_fill_default`）に対し WCAG 2.1 の本文基準 4.5:1 以上の
/// コントラスト比を満たすよう選んである（`default_colors_are_readable_on_both_themes` が検証）。
const DEFAULT_COLORS: &[(FileTypeGroup, u32, u32)] = &[
    // (グループ, ライト, ダーク)
    (FileTypeGroup::Executable, 0xB3261E, 0xFF8A80),
    (FileTypeGroup::Archive, 0x7A3E9D, 0xD9A6F2),
    (FileTypeGroup::Image, 0x136F2E, 0x6FD98A),
    (FileTypeGroup::Video, 0x8A4B00, 0xF0B06A),
    (FileTypeGroup::Audio, 0x00696B, 0x5FD6D9),
    (FileTypeGroup::Document, 0x1A5FB4, 0x8AB8F0),
];

/// 偽装名の警告色（`0xRRGGBB`。ライト, ダーク）。#1372。
///
/// # なぜ橙ではないか
///
/// 元となった As/R は橙を使い、Issue も既定を橙系としていた。しかしこのアプリでは橙が
/// 既に埋まっている——`Video` の既定色が色相 ≈32°、`Executable` が ≈3° で、その間に
/// 警告橙を置くと**最も警告対象になりやすい実行ファイルの色**から 10° ほどしか離れない。
/// 「最優先の警告」が既存グループと見分けられないのでは意味がないため、マゼンタ系を採る。
///
/// 色相環で最も混みやすいのは `Executable`（≈3°）と `Archive`（≈278°）の間で、そこを
/// 二等分する位置が採り得る最大の余裕（約 42°）になる。ライト・ダークとも**その二等分点を
/// 狙って**あり、`warning_color_is_distinct_from_every_group_color` が
/// `MIN_WARNING_HUE_DISTANCE`（40°）を門にして守る。
/// ダーク側を素直に「ライトを明るくした色」にすると `Executable` のダーク色（`#FF8A80`）と
/// R・G が同値になり、**最も弁別が要る組み合わせ**（偽装名 vs 素の実行ファイル）が
/// いちばん近くなるので、青を足して離してある。
const SUSPICIOUS_COLOR: (u32, u32) = (0xA3006E, 0xFF82D1);

/// 属性による色分け（#1438）が見る属性。config の `attr` に書く綴りと 1 対 1 に対応する。
///
/// `FILE_ATTRIBUTE_*` を直接書かせず enum を挟むのは、`attributes` に載り得るビットのうち
/// **色分けの材料として意味があるものだけ**を通すため。`DIRECTORY` は `is_dir` で表せるし、
/// `REPARSE_POINT` は再帰走査のガード（#1402）が使う内部の都合で、どちらも「この項目を
/// 目立たせたい」という利用者の語彙ではない。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum FileAttrKind {
    /// 読み取り専用（`FILE_ATTRIBUTE_READONLY`）。
    ReadOnly,
    /// 隠し（`FILE_ATTRIBUTE_HIDDEN`）。既定の規則には入らない（淡色表示 `dim_hidden` がある）。
    Hidden,
    /// システム（`FILE_ATTRIBUTE_SYSTEM`）。
    System,
    /// アーカイブ（`FILE_ATTRIBUTE_ARCHIVE`）。**書庫グループ（`FileTypeGroup::Archive`）とは
    /// 別物**で、ほぼ全てのファイルに立っているので既定の規則には入らない。
    Archive,
    /// NTFS 圧縮（`FILE_ATTRIBUTE_COMPRESSED`）。
    Compressed,
    /// NTFS 暗号化（`FILE_ATTRIBUTE_ENCRYPTED`）。
    Encrypted,
}

impl FileAttrKind {
    /// 全属性。config の綴りを検査する走査に使う。
    pub const ALL: [FileAttrKind; 6] = [
        FileAttrKind::ReadOnly,
        FileAttrKind::Hidden,
        FileAttrKind::System,
        FileAttrKind::Archive,
        FileAttrKind::Compressed,
        FileAttrKind::Encrypted,
    ];

    /// config キー用の安定文字列。
    pub fn as_str(self) -> &'static str {
        match self {
            FileAttrKind::ReadOnly => "readonly",
            FileAttrKind::Hidden => "hidden",
            FileAttrKind::System => "system",
            FileAttrKind::Archive => "archive",
            FileAttrKind::Compressed => "compressed",
            FileAttrKind::Encrypted => "encrypted",
        }
    }

    /// config 文字列から復元する（[`as_str`](Self::as_str) の逆）。未知の綴りは `None`。
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// 対応する `FILE_ATTRIBUTE_*` のビット。
    ///
    /// 値を書かず `windows` クレートの定数から取る。手で書いた `0x800` が実は別の属性だった、
    /// という取り違えは読み直しても気付けない（#1946 と同じ形）。
    fn bit(self) -> u32 {
        match self {
            FileAttrKind::ReadOnly => FILE_ATTRIBUTE_READONLY.0,
            FileAttrKind::Hidden => FILE_ATTRIBUTE_HIDDEN.0,
            FileAttrKind::System => FILE_ATTRIBUTE_SYSTEM.0,
            FileAttrKind::Archive => FILE_ATTRIBUTE_ARCHIVE.0,
            FileAttrKind::Compressed => FILE_ATTRIBUTE_COMPRESSED.0,
            FileAttrKind::Encrypted => FILE_ATTRIBUTE_ENCRYPTED.0,
        }
    }

    /// ディレクトリに対して**その属性が言葉どおりの意味を持つ**か。
    ///
    /// `READONLY` だけが `false`。**フォルダーに立つこのビットは「読み取り専用」ではなく
    /// 「カスタム表示あり（`desktop.ini` を持つ）」の印**で、Microsoft のドキュメントも
    /// ディレクトリでは honored されないと明記している。実測（開発機・2026-09-05）でも
    /// ユーザープロファイル直下 62 フォルダー中 **13 が `READONLY`**——Desktop / Documents /
    /// Downloads / Pictures / OneDrive が並ぶ。当ててしまうと**最もよく開くフォルダーが軒並み
    /// 属性色**になり、色が何も伝えなくなる（#1571 が `SFGAO_READONLY` を実属性へ写さなかったのと
    /// 同じ形の取り違え）。
    ///
    /// 他の属性はフォルダーでも意味が変わらない（システムフォルダー・隠しフォルダー・
    /// NTFS 圧縮/暗号化はディレクトリ単位で付く）。
    ///
    /// **これは規則表の唯一の例外**——`attr = "readonly"` と書いた利用者でも、フォルダーには
    /// 色が付かない（他は「解釈できない行だけ捨てる」で、書いた行は必ず効く）。#1474 の
    /// 評価式基盤で `when = "<式>"` を書けるようになったら、この例外は
    /// `readonly && !is_dir` を利用者が自分で書ける形になって消せる。
    fn applies_to_dir(self) -> bool {
        !matches!(self, FileAttrKind::ReadOnly)
    }
}

/// 属性の色分けを有効にしたときに使う既定の規則（#1438）。**並びが評価順**。
///
/// 2 規則とも同じ色になる（[`DEFAULT_ATTRIBUTE_COLOR`]）。理由はモジュール doc の
/// 「属性による色分け」——名前列に残っている色相の隙間が 1 本しかない。
const DEFAULT_ATTRIBUTE_RULES: &[FileAttrKind] = &[FileAttrKind::ReadOnly, FileAttrKind::System];

/// 属性の色（`0xRRGGBB`。ライト, ダーク）。#1438。
///
/// 色相 ≈85°（黄緑）は、既存 7 色（6 グループ + 偽装名の警告）の色相を実測して**唯一
/// 40° 以上の余裕が残っていた隙間**（`Video` 32.6° と `Image` 137.6° の間）の中央。
/// `attribute_color_is_distinct_from_every_group_color` が門になって守る。
///
/// ライト/ダークとも同じ色相に置き、明度だけで下地に合わせてある——ここで色相を動かすと
/// 「テーマを切り替えたら属性色が別の意味に見える」ことになる。
const DEFAULT_ATTRIBUTE_COLOR: (u32, u32) = (0x467800, 0xA5D364);

/// 更新日時の経過時間の帯（#1416）。並び順が新しい順で、そのまま
/// `FileColorTable` が持つ色表の添字になる。
///
/// 境界は固定（24 時間 / 7 日 / 30 日）で設定にしない。帯の数と境界を可変にすると、
/// 「既定色と帯が 1 対 1 に対応する」という前提が崩れて上書きの規約が書けなくなる。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum AgeBand {
    /// 24 時間以内。
    Day,
    /// 7 日以内。
    Week,
    /// 30 日以内。
    Month,
    /// それ以前。
    Older,
}

impl AgeBand {
    /// 新しい順の全帯。config 上書きの走査と既定色の添字を兼ねる。
    pub const ALL: [AgeBand; 4] = [AgeBand::Day, AgeBand::Week, AgeBand::Month, AgeBand::Older];

    /// config キー用の安定文字列。
    pub fn as_str(self) -> &'static str {
        match self {
            AgeBand::Day => "day",
            AgeBand::Week => "week",
            AgeBand::Month => "month",
            AgeBand::Older => "older",
        }
    }

    /// config 文字列から帯を復元する（[`as_str`](Self::as_str) の逆）。未知の綴りは `None`。
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|b| b.as_str() == s)
    }

    /// [`ALL`](Self::ALL) 内での位置（＝色表の添字）。
    fn index(self) -> usize {
        match self {
            AgeBand::Day => 0,
            AgeBand::Week => 1,
            AgeBand::Month => 2,
            AgeBand::Older => 3,
        }
    }

    /// 経過時間が属する帯。境界ちょうどは**新しい側**（「24 時間以内」に 24 時間を含む）。
    fn of(elapsed: Duration) -> Self {
        const DAY: Duration = Duration::from_secs(24 * 60 * 60);
        const WEEK: Duration = Duration::from_secs(7 * 24 * 60 * 60);
        const MONTH: Duration = Duration::from_secs(30 * 24 * 60 * 60);
        if elapsed <= DAY {
            AgeBand::Day
        } else if elapsed <= WEEK {
            AgeBand::Week
        } else if elapsed <= MONTH {
            AgeBand::Month
        } else {
            AgeBand::Older
        }
    }
}

/// 帯ごとの既定色（`0xRRGGBB`。ライト, ダーク）。[`AgeBand::ALL`] と同じ並び。
///
/// 新しいほど暖色・古いほど寒色という「熱」の並びにしてある（One Commander の hot/cold）。
/// 隣り合う帯の色相が近いのはランプとして正しいので、弁別の門は色相距離ではなく
/// **CIELAB の ΔE**（`age_bands_are_mutually_distinguishable` が検証）。色相距離を門にすると
/// 4 帯を虹色に散らすことを強いられ、「どちらが新しいか」が読めなくなる。
///
/// 拡張子グループの色（[`DEFAULT_COLORS`]）と色相が近い組み合わせはあるが、両者は
/// **別々の列**に出るので取り違えようがない（名前列＝拡張子・更新日時列＝経過時間）。
const DEFAULT_AGE_COLORS: &[(AgeBand, u32, u32)] = &[
    // (帯, ライト, ダーク)
    (AgeBand::Day, 0xC43E00, 0xFF9E6B),
    (AgeBand::Week, 0x8A6A00, 0xE0C060),
    (AgeBand::Month, 0x1A6E5E, 0x66D6BC),
    (AgeBand::Older, 0x5B6270, 0xA8B0BE),
];

/// 解決済みの「拡張子 → 行テキスト色」表。
///
/// 空の表＝色分けなし（設定で無効・ハイコントラスト）。キーが `&'static str` なのは
/// [`FileTypeGroup::extensions`] の静的表をそのまま借りるため（1 行ごとの文字列確保が無い）。
#[derive(Debug, Default)]
pub struct FileColorTable {
    by_extension: HashMap<&'static str, COLORREF>,
    /// 隠し属性の項目を淡色にするか。
    dim_hidden: bool,
    /// 偽装名（#1372）に塗る警告色。`None` は警告なし（設定で無効・ハイコントラスト）。
    /// 判定そのものを走らせるかの門でもあるので、無効時は名前の走査も起きない。
    suspicious: Option<COLORREF>,
    /// 更新日時列に塗る経過時間の色（#1416）。[`AgeBand::ALL`] と同じ並び。
    /// `None` は色分けなし（**既定**・設定で無効・ハイコントラスト）。判定の門でもあるので、
    /// 無効時は現在時刻の取得すら起きない。
    age: Option<[COLORREF; AgeBand::ALL.len()]>,
    /// 作成日時列に塗る経過時間の色（#1438）。中身は [`age`](Self::age) と**同じ色表**で、
    /// 列ごとに独立した門として持つ（片方だけ有効にできる）。`None` は色分けなし（**既定**）。
    created_age: Option<[COLORREF; AgeBand::ALL.len()]>,
    /// 属性による名前の色（#1438）。`(属性, 色)` を**評価順**に並べたもので、最初に当たった
    /// 規則の色を使う。空＝色分けなし（**既定**・設定で無効・ハイコントラスト・規則が 1 つも
    /// 解釈できなかった）。判定の門でもあるので、空なら属性の照合すら起きない。
    ///
    /// ビットではなく [`FileAttrKind`] を持つのは、当たり判定がビットだけで決まらないため
    /// （[`FileAttrKind::applies_to_dir`]）。
    attributes: Vec<(FileAttrKind, COLORREF)>,
}

impl FileColorTable {
    /// 現在のテーマトークンと設定から表を組む。
    ///
    /// ハイコントラストでは常に空・淡色化なしになる（引数の設定値によらない）。
    pub fn build(tokens: &ColorTokens, config: &AppConfig) -> Self {
        if tokens.high_contrast {
            return Self::default();
        }
        // 下地の明暗はすべての色が使うので、`enabled` の早期 return より前に決める。
        let dark = is_dark_surface(tokens.layer_fill_default);
        // 経過時間の帯の色表は更新日時列と作成日時列で共用する。**組むのは 1 回**——
        // 列ごとに `resolve_age_colors` を呼ぶと、壊れた上書きの警告ログが 2 度出る。
        let (age_modified, age_created) = (
            config.modified_age_colors_enabled(),
            config.created_age_colors_enabled(),
        );
        let bands = (age_modified || age_created).then(|| resolve_age_colors(config, dark));
        let mut table = Self {
            by_extension: HashMap::new(),
            dim_hidden: config.dim_hidden_files(),
            // 警告色（#1372）は `enabled` より手前で解決する。拡張子別の色分けを切っても
            // 警告は残る（`dim_hidden` と同じ独立性）。
            suspicious: config
                .warn_suspicious_names()
                .then(|| to_colorref(resolve_suspicious_rgb(config, dark))),
            // 経過時間の色（#1416 / #1438）も `enabled` より手前。乗る列が別
            // （名前列 / 更新日時列 / 作成日時列）で、片方を切ったらもう片方も切る、
            // という関係が無い。
            age: if age_modified { bands } else { None },
            created_age: if age_created { bands } else { None },
            // 属性の色（#1438）も `enabled` より手前だが、こちらは**同じ名前列**に乗る。
            // それでも独立にしてあるのは、拡張子色分けが「種別を色で表す」装飾の好みなのに対し、
            // 属性色は「この項目の扱いに注意が要る」という状態の表示だから（`dim_hidden` と同じ）。
            attributes: if config.attribute_colors_enabled() {
                resolve_attribute_rules(config, dark)
            } else {
                Vec::new()
            },
        };
        if !config.file_colors_enabled() {
            return table;
        }
        let overrides = config.file_color_overrides(dark);
        for (group, light_rgb, dark_rgb) in DEFAULT_COLORS {
            // 設定の上書きは項目ごとに解釈する。読めない色・未知のグループ名は
            // そのエントリだけ捨て、他のグループの色は既定のまま生かす。
            let rgb = match overrides.get(group.as_str()) {
                Some(text) => match parse_hex_rgb(text) {
                    Some(rgb) => rgb,
                    None => {
                        log::warn!(
                            "[file_colors] グループ {} の色 {text:?} を解釈できないため既定を使う",
                            group.as_str()
                        );
                        if dark { *dark_rgb } else { *light_rgb }
                    }
                },
                None => {
                    if dark {
                        *dark_rgb
                    } else {
                        *light_rgb
                    }
                }
            };
            let color = to_colorref(rgb);
            for ext in group.extensions() {
                table.by_extension.insert(ext, color);
            }
        }
        for key in overrides.keys() {
            if FileTypeGroup::parse(key).is_none() {
                log::warn!("[file_colors] 未知のグループ名 {key:?} を無視する");
            }
        }
        table
    }

    /// 拡張子（ドットなし）に対応する色。未登録なら `None`。
    ///
    /// 静的表は ASCII 小文字なので、まず入力をそのまま引き、外れたときだけ小文字化して
    /// 引き直す。ほとんどの拡張子は既に小文字で、1 行ごとの確保を避けられる。
    fn color_for_extension(&self, ext: &str) -> Option<COLORREF> {
        if let Some(color) = self.by_extension.get(ext) {
            return Some(*color);
        }
        if ext.bytes().any(|b| b.is_ascii_uppercase()) {
            let lower = ext.to_ascii_lowercase();
            return self.by_extension.get(lower.as_str()).copied();
        }
        None
    }

    /// 属性ビット集合に**最初に当たった**規則の色（#1438）。当たらなければ `None`。
    ///
    /// 走査は規則の並び順そのもの。規則は多くて 6 本（[`FileAttrKind::ALL`] の数）で、
    /// 1 本ずつのビット判定しか無いので `decorate` が可視行ごとに呼んでも問題にならない。
    ///
    /// `is_dir` を取るのは、ディレクトリでは意味が変わる属性があるため
    /// （[`FileAttrKind::applies_to_dir`]）。当たらない規則は**飛ばして次を見る**——
    /// そこで走査を打ち切ると、`readonly` を先頭に書いた利用者の 2 本目以降が
    /// フォルダーに対してだけ効かなくなる。
    fn attribute_color(&self, attributes: u32, is_dir: bool) -> Option<COLORREF> {
        self.attributes
            .iter()
            .find(|(kind, _)| (!is_dir || kind.applies_to_dir()) && attributes & kind.bit() != 0)
            .map(|(_, color)| *color)
    }
}

/// 設定と下地の明暗から警告色（`0xRRGGBB`）を決める。読めない上書きは既定へ倒す。
///
/// グループ色の上書きと同じく「壊れた 1 行で機能ごと落とさない」——警告色が読めないから
/// といって警告を出さなくなるのは、設定の書き損じが安全機能を黙らせることになる。
fn resolve_suspicious_rgb(config: &AppConfig, dark: bool) -> u32 {
    let (light_rgb, dark_rgb) = SUSPICIOUS_COLOR;
    let fallback = if dark { dark_rgb } else { light_rgb };
    match config.suspicious_name_color(dark) {
        Some(text) => parse_hex_rgb(text).unwrap_or_else(|| {
            log::warn!("[file_colors] 偽装名の警告色 {text:?} を解釈できないため既定を使う");
            fallback
        }),
        None => fallback,
    }
}

/// 設定と下地の明暗から経過時間の帯ごとの色（#1416）を決める。
///
/// グループ色の上書きと同じく「壊れた 1 行で機能ごと落とさない」——読めない色・未知の帯名は
/// そのエントリだけ捨て、他の帯は既定のまま生かす。
fn resolve_age_colors(config: &AppConfig, dark: bool) -> [COLORREF; AgeBand::ALL.len()] {
    let overrides = config.modified_age_color_overrides(dark);
    let mut colors = [COLORREF(0); AgeBand::ALL.len()];
    for (band, light_rgb, dark_rgb) in DEFAULT_AGE_COLORS {
        let fallback = if dark { *dark_rgb } else { *light_rgb };
        let rgb = match overrides.get(band.as_str()) {
            Some(text) => parse_hex_rgb(text).unwrap_or_else(|| {
                log::warn!(
                    "[file_colors] 経過時間の帯 {} の色 {text:?} を解釈できないため既定を使う",
                    band.as_str()
                );
                fallback
            }),
            None => fallback,
        };
        colors[band.index()] = to_colorref(rgb);
    }
    for key in overrides.keys() {
        if AgeBand::parse(key).is_none() {
            log::warn!("[file_colors] 未知の経過時間の帯 {key:?} を無視する");
        }
    }
    colors
}

/// 設定と下地の明暗から属性の色分け規則（#1438）を評価順に組む。
///
/// 規則を**書いていない**（`None`）なら内蔵既定（[`DEFAULT_ATTRIBUTE_RULES`]）を使い、
/// **空の表を書いた**（`Some(&[])`）なら規則なしになる。両者を潰すと、空の表を書いた利用者に
/// 既定の規則が戻ってくる。
///
/// グループ色の上書きと同じく「壊れた 1 行で機能ごと落とさない」——属性名の無い行・未知の
/// 属性名の行はその行だけ捨て、読めない色は既定色へ倒して規則自体は生かす。**全部の行が
/// 落ちたら規則なし**で、そこで内蔵既定へ戻したりはしない（利用者が置き換えた規則が
/// 黙って復活するほうが説明が付かない）。
fn resolve_attribute_rules(config: &AppConfig, dark: bool) -> Vec<(FileAttrKind, COLORREF)> {
    let (light_rgb, dark_rgb) = DEFAULT_ATTRIBUTE_COLOR;
    let fallback = if dark { dark_rgb } else { light_rgb };
    let Some(configured) = config.attribute_color_rules() else {
        return DEFAULT_ATTRIBUTE_RULES
            .iter()
            .map(|kind| (*kind, to_colorref(fallback)))
            .collect();
    };
    let mut rules = Vec::with_capacity(configured.len());
    for rule in configured {
        let Some(name) = rule.attr.as_deref() else {
            log::warn!("[file_colors] 属性名の無い色分け規則を無視する");
            continue;
        };
        let Some(kind) = FileAttrKind::parse(name) else {
            log::warn!("[file_colors] 未知の属性名 {name:?} の色分け規則を無視する");
            continue;
        };
        let text = if dark {
            rule.dark.as_deref()
        } else {
            rule.light.as_deref()
        };
        let rgb = match text {
            Some(text) => parse_hex_rgb(text).unwrap_or_else(|| {
                log::warn!("[file_colors] 属性 {name} の色 {text:?} を解釈できないため既定を使う");
                fallback
            }),
            None => fallback,
        };
        rules.push((kind, to_colorref(rgb)));
    }
    rules
}

/// `time` から今までの経過時間。
///
/// 未来の日時（クロック差・書庫やクラウドの申告値）は `duration_since` が `Err` を返す。
/// 経過 0＝最も新しい帯へ倒す（「古い」と誤って伝えるより無難）。
fn elapsed_since(time: SystemTime) -> Duration {
    SystemTime::now()
        .duration_since(time)
        .unwrap_or(Duration::ZERO)
}

/// 色表の共有ハンドル。`WindowState` が 1 つ持ち、各モデルの
/// [`FileColorDecorator`] とテーマ再適用が同じ実体を見る。
#[derive(Clone, Default)]
pub struct FileColorState {
    table: Arc<RwLock<FileColorTable>>,
}

impl FileColorState {
    pub fn new() -> Self {
        Self::default()
    }

    /// 現在のテーマ・設定から色表を作り直す（テーマ再適用・設定変更から呼ぶ）。
    /// 既存のモデルは `Arc` 越しに同じ実体を見ているため、次の再描画で新しい色になる。
    pub fn refresh(&self, tokens: &ColorTokens, config: &AppConfig) {
        let table = FileColorTable::build(tokens, config);
        if let Ok(mut guard) = self.table.write() {
            *guard = table;
        }
    }

    /// モデル構築（`build_list_model`）時に差す装飾器を返す。
    pub fn decorator(&self) -> FileColorDecorator {
        FileColorDecorator {
            table: self.table.clone(),
        }
    }
}

/// 拡張子グループの色と隠しファイルの淡色表示（#865）、偽装名の警告色（#1372）を行う
/// [`RowDecorator`]。
#[derive(Clone)]
pub struct FileColorDecorator {
    table: Arc<RwLock<FileColorTable>>,
}

impl RowDecorator for FileColorDecorator {
    fn decorate(&self, item: &FileItem, roles: &mut ItemRoles) {
        // `..` は隣接フォルダーの入口であって、そのフォルダーの項目ではない。属性も名前も
        // 親のものが入り得るので、色分け・淡色化のどちらの対象にもしない（#1274 / #1103 と同型）。
        if item.file_type == FileType::ParentDir {
            return;
        }
        let Ok(table) = self.table.read() else {
            return;
        };
        // 偽装名の警告（#1372）が拡張子グループの色に**優先する**。`invoice.pdf.exe` は
        // 実行ファイルでもあるが、ここで実行ファイル色を出しては「実行ファイルだと分かる形で
        // 表示されている」ことになり、警告の意味が消える。
        //
        // 表が警告色を持たない（設定で無効・ハイコントラスト）ときは短絡して、名前の走査
        // （`suspicion`）自体を起こさない——`decorate` は可視行ごと・再描画ごとに走る。
        if let Some(color) = table.suspicious
            && suspicion(&item.name, item.is_dir()).is_some()
        {
            roles.text_color = Some(color.0);
        }
        // 属性の色（#1438）は拡張子グループの色に**優先する**。属性はこの項目 1 つの状態を
        // 表すのに対し、拡張子はその種別＝集合の話で、既定オフのこちらを入れたのは利用者自身
        // だから——切り替えた本人が期待するのは「属性が見える」ことのほう。
        //
        // **ディレクトリを除外しない。** 拡張子色分けは中身の種別を表すのでフォルダーに
        // 付けないが、読み取り専用フォルダー・システムフォルダーは属性そのものに意味がある。
        //
        // 表が規則を持たない（既定・設定で無効・ハイコントラスト）ときは短絡して、属性の
        // 照合すら起こさない——`decorate` は可視行ごと・再描画ごとに走る。
        else if let Some(color) = table.attribute_color(item.attributes, item.is_dir()) {
            roles.text_color = Some(color.0);
        }
        // ディレクトリは拡張子を持ち得る（`foo.bak\`）が、グループ分けは中身の種別を表すもの
        // なので付けない。検索の `type=` フィルターが `!item.is_dir()` を課すのと同じ判断。
        //
        // 拡張子は `path` ではなく実名から取る（[`FileItem::extension_str`]）。Google Drive / Box は
        // `path` が `gdrive://{id}` / `box://{id}` の不透明 ID で拡張子を持たず、`path` を見ると
        // これらの FS のファイルが**丸ごと無色**になる。
        else if !item.is_dir()
            && let Some(ext) = item.extension_str()
            && let Some(color) = table.color_for_extension(ext)
        {
            roles.text_color = Some(color.0);
        }
        if table.dim_hidden && item.is_hidden() {
            roles.dimmed = true;
        }
        // 更新日時列の経過時間色（#1416）。名前列とは別のロールなので、上の拡張子色・警告色と
        // 奪い合わない（同じ行に両方出る）。
        //
        // 表が色を持たない（既定・設定で無効・ハイコントラスト）ときは短絡して、現在時刻の
        // 取得すら起こさない——`decorate` は可視行ごと・再描画ごとに走り、さらに列幅の
        // オートフィット（#1829）の候補集めは**モデル全周**で `data()` を引く。日時を持たない FS の
        // 項目（`last_modified: None`）は更新日時列も `----` なので、色も付けない。
        if let Some(age) = table.age
            && let Some(modified) = item.last_modified
        {
            roles.modified_color = Some(age[AgeBand::of(elapsed_since(modified)).index()].0);
        }
        // 作成日時列の経過時間色（#1438）。色表は上と同じだが門は別で、更新日時列だけ・
        // 作成日時列だけ、のどちらでも有効にできる。作成日時を持たない FS（S3・SFTP/FTP・
        // 書庫・Dropbox。#1748）の項目は列も `----` なので、色も付けない。
        if let Some(age) = table.created_age
            && let Some(created) = item.created
        {
            roles.created_color = Some(age[AgeBand::of(elapsed_since(created)).index()].0);
        }
    }
}

// 綴りの解釈（`parse_hex_rgb`）と `COLORREF` への変換（`to_colorref`）は
// `presentation::theme::color_tokens` から借りる。交互行色（#1430）も設定から色を受けるので、
// 受け付ける綴りが 2 か所で少しずつずれないよう解釈器を 1 本にしてある。

/// 下地が暗いか。ダーク/ライトのどちらの既定色を採るかの判定に使う。
///
/// テーマの `mode` ではなく**実際の下地の明るさ**で決めるのは、`ThemeMode::System` の解決結果を
/// ここで再現しないため。トークンは既に解決済みの色なので、それを見れば必ず一致する。
fn is_dark_surface(bg: COLORREF) -> bool {
    relative_luminance(colorref_to_rgb(bg)) < 0.5
}

/// `COLORREF`（`0x00BBGGRR`）を `0xRRGGBB` へ。
fn colorref_to_rgb(color: COLORREF) -> u32 {
    let (b, g, r) = (
        (color.0 >> 16) & 0xFF,
        (color.0 >> 8) & 0xFF,
        color.0 & 0xFF,
    );
    (r << 16) | (g << 8) | b
}

/// WCAG 2.1 の相対輝度（0.0..=1.0）。
fn relative_luminance(rgb: u32) -> f64 {
    let channel = |shift: u32| {
        let c = ((rgb >> shift) & 0xFF) as f64 / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{AttributeRuleConfig, FileColorConfig};
    use crate::presentation::theme::color_tokens::{AccentColors, SystemColors};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    /// 既定色に要求するコントラスト比（WCAG 2.1 の本文テキスト基準）。
    const MIN_CONTRAST_RATIO: f64 = 4.5;

    /// WCAG 2.1 のコントラスト比（1.0..=21.0）。
    fn contrast_ratio(a: u32, b: u32) -> f64 {
        let (la, lb) = (relative_luminance(a), relative_luminance(b));
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn tokens(dark: bool) -> ColorTokens {
        ColorTokens::new(dark, AccentColors::DEFAULT)
    }

    /// ローカル FS の項目（`path` の末尾が `name` と一致する）。
    fn item(name: &str, file_type: FileType, attributes: u32) -> FileItem {
        item_at(name, &format!("C:\\dir\\{name}"), file_type, attributes)
    }

    /// `name` と `path` を独立に与える。フラット ID の FS（`gdrive://` / `box://`）のように、
    /// パスから実名を復元できない項目を組み立てるため。
    fn item_at(name: &str, path: &str, file_type: FileType, attributes: u32) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            file_type,
            0,
            None,
            attributes,
        )
    }

    fn decorate(state: &FileColorState, item: &FileItem) -> ItemRoles {
        let mut roles = ItemRoles::default();
        state.decorator().decorate(item, &mut roles);
        roles
    }

    /// 既定を素直に使う設定（セクションごと無い旧 config と同じ状態）。
    fn default_config() -> AppConfig {
        AppConfig::default()
    }

    #[test]
    fn default_colors_are_readable_on_both_themes() {
        // 受け入れ基準「ライト/ダーク両テーマで可読性が保たれる」を目視でなく検査で押さえる。
        // 色を足す・変えるときはここが門になる。偽装名の警告色（#1372）も同じ門を通す
        // ——最優先で目に入るべき色が、下地に沈んでいては本末転倒。
        for dark in [false, true] {
            let bg = colorref_to_rgb(tokens(dark).layer_fill_default);
            let warning = if dark {
                SUSPICIOUS_COLOR.1
            } else {
                SUSPICIOUS_COLOR.0
            };
            let attribute = if dark {
                DEFAULT_ATTRIBUTE_COLOR.1
            } else {
                DEFAULT_ATTRIBUTE_COLOR.0
            };
            let subjects = DEFAULT_COLORS
                .iter()
                .map(|(group, light_rgb, dark_rgb)| {
                    (group.as_str(), if dark { *dark_rgb } else { *light_rgb })
                })
                .chain([("偽装名の警告", warning), ("属性", attribute)]);
            for (label, fg) in subjects {
                let ratio = contrast_ratio(fg, bg);
                assert!(
                    ratio >= MIN_CONTRAST_RATIO,
                    "{label} の {} 用色 #{fg:06X} は下地 #{bg:06X} に対し {ratio:.2}:1 で {MIN_CONTRAST_RATIO}:1 未満",
                    if dark { "ダーク" } else { "ライト" },
                );
            }
        }
    }

    /// 警告色に要求する、どのグループ色からの色相差（度）。
    ///
    /// 「最優先の警告」は一目で他と違って見えなければ意味がない。Issue が挙げた橙は
    /// `Video`（≈32°）と `Executable`（≈3°）に挟まれてこの距離を取れず、既定を
    /// マゼンタ系にした理由そのものがここに書いてある。
    ///
    /// 値は**採り得る最大（`Executable` と `Archive` の間を二等分した約 42°）のすぐ下**に
    /// 置いてある。緩めると「門は通るが実際には近い」色を見逃す——実際、最初のダーク既定
    /// `#FF8AC8` は `Executable` のダーク色と 36.5° しか離れておらず、門が 25° だったために
    /// 素通りしていた（セルフレビュー medium）。
    const MIN_WARNING_HUE_DISTANCE: f64 = 40.0;

    /// `0xRRGGBB` の色相（0..360 度）。無彩色（R=G=B）は `None`。
    fn hue_degrees(rgb: u32) -> Option<f64> {
        let (r, g, b) = (
            ((rgb >> 16) & 0xFF) as f64 / 255.0,
            ((rgb >> 8) & 0xFF) as f64 / 255.0,
            (rgb & 0xFF) as f64 / 255.0,
        );
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let chroma = max - min;
        if chroma <= f64::EPSILON {
            return None;
        }
        let h = if max == r {
            ((g - b) / chroma).rem_euclid(6.0)
        } else if max == g {
            (b - r) / chroma + 2.0
        } else {
            (r - g) / chroma + 4.0
        };
        Some((h * 60.0).rem_euclid(360.0))
    }

    /// 色相環上の最短距離（0..=180 度）。
    fn hue_distance(a: f64, b: f64) -> f64 {
        let d = (a - b).abs().rem_euclid(360.0);
        d.min(360.0 - d)
    }

    #[test]
    fn warning_color_is_distinct_from_every_group_color() {
        // 警告色を拡張子グループのどれかと同系にすると、「最優先の警告」がただの
        // 別グループに見える。既定色を変えるときはここが門になる（橙を選ぶと
        // `executable` / `video` との距離で落ちる）。
        for dark in [false, true] {
            let warning = if dark {
                SUSPICIOUS_COLOR.1
            } else {
                SUSPICIOUS_COLOR.0
            };
            let warning_hue = hue_degrees(warning)
                .unwrap_or_else(|| panic!("警告色 #{warning:06X} が無彩色で色相を持たない"));
            for (group, light_rgb, dark_rgb) in DEFAULT_COLORS {
                let fg = if dark { *dark_rgb } else { *light_rgb };
                let Some(group_hue) = hue_degrees(fg) else {
                    continue;
                };
                let distance = hue_distance(warning_hue, group_hue);
                assert!(
                    distance >= MIN_WARNING_HUE_DISTANCE,
                    "警告色 #{warning:06X}（色相 {warning_hue:.0}°）は {} の {} 用色 #{fg:06X}（{group_hue:.0}°）と {distance:.0}° しか離れていない",
                    group.as_str(),
                    if dark { "ダーク" } else { "ライト" },
                );
            }
        }
    }

    #[test]
    fn default_colors_cover_every_extension_backed_group() {
        // 拡張子を持つグループに色を割り当て忘れると、そのグループだけ静かに無色になる。
        // グループを足したらここで落ちる。
        for group in FileTypeGroup::ALL {
            let has_extensions = !group.extensions().is_empty();
            let has_color = DEFAULT_COLORS.iter().any(|(g, _, _)| g == group);
            assert_eq!(
                has_extensions,
                has_color,
                "{} の拡張子表と既定色の有無が食い違う",
                group.as_str()
            );
        }
    }

    /// `config.toml.example` の `# [file_colors.<section>]` ブロックから
    /// 「キー → `0xRRGGBB`」を読む。`section` は拡張子グループの `light` / `dark`（#865）と
    /// 経過時間の帯の `age_light` / `age_dark`（#1416）のいずれか。
    fn documented_colors(section: &str) -> BTreeMap<String, u32> {
        let example = include_str!("../../../config.toml.example");
        let header = format!("# [file_colors.{section}]");
        let mut out = BTreeMap::new();
        let mut inside = false;
        for line in example.lines() {
            let line = line.trim_end();
            if line == header {
                inside = true;
                continue;
            }
            if !inside {
                continue;
            }
            // コメント記号だけの行・非コメント行でブロックの終わり。
            let Some(body) = line.strip_prefix("# ") else {
                break;
            };
            let Some((name, value)) = body.split_once('=') else {
                break;
            };
            let rgb = parse_hex_rgb(value.trim().trim_matches('"'))
                .unwrap_or_else(|| panic!("example の {section} 行が読めない: {line}"));
            out.insert(name.trim().to_string(), rgb);
        }
        assert!(!out.is_empty(), "example に {header} ブロックが無い");
        out
    }

    #[test]
    fn config_example_documents_the_current_defaults() {
        // 既定色やグループを変えたのに `config.toml.example` が古いまま、という drift を止める
        // （キーバインド一覧が `binding.rs` の表と同期しているのと同じ狙い）。
        for (theme, dark) in [("light", false), ("dark", true)] {
            let documented = documented_colors(theme);
            let actual: BTreeMap<String, u32> = DEFAULT_COLORS
                .iter()
                .map(|(g, light, dk)| (g.as_str().to_string(), if dark { *dk } else { *light }))
                .collect();
            assert_eq!(
                documented, actual,
                "config.toml.example の [file_colors.{theme}] が既定色と食い違う"
            );
        }
    }

    #[test]
    fn light_and_dark_resolve_to_different_colors() {
        let light = FileColorTable::build(&tokens(false), &default_config());
        let dark = FileColorTable::build(&tokens(true), &default_config());
        let l = light.color_for_extension("exe").expect("ライトで色がない");
        let d = dark.color_for_extension("exe").expect("ダークで色がない");
        assert_ne!(l, d, "テーマで色が切り替わっていない");
    }

    #[test]
    fn known_extension_gets_group_color() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let expected = to_colorref(DEFAULT_COLORS[0].1).0; // Executable / ライト
        assert_eq!(
            decorate(&state, &item("setup.exe", FileType::File, 0)).text_color,
            Some(expected)
        );
        // 大文字の拡張子も同じ色になる。
        assert_eq!(
            decorate(&state, &item("SETUP.EXE", FileType::File, 0)).text_color,
            Some(expected)
        );
    }

    #[test]
    fn flat_id_filesystems_are_colored_by_display_name() {
        // Google Drive / Box の `path` は `gdrive://{id}` / `box://{id}` という不透明 ID で、
        // 拡張子を持たない。`path` から拡張子を取る実装ではこれらの FS のファイルが丸ごと
        // 無色になる（PR#1285 レビュー P2）。判定は実名（`name`）から行う。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let document = to_colorref(DEFAULT_COLORS[5].1).0; // Document / ライト
        for path in ["gdrive://1a2B3c4D5e", "box://1234567890"] {
            assert_eq!(
                decorate(&state, &item_at("report.pdf", path, FileType::File, 0)).text_color,
                Some(document),
                "{path} が実名で色分けされない"
            );
        }
    }

    #[test]
    fn opaque_id_path_is_never_read_as_an_extension() {
        // 逆向きの守り: ID に `.` が紛れ込んでも、それを拡張子と誤読して色を付けない。
        // 実名に拡張子が無ければ無色が正しい。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(
                &state,
                &item_at("README", "gdrive://abc.exe", FileType::File, 0)
            )
            .text_color,
            None
        );
    }

    #[test]
    fn unknown_extension_and_directories_stay_uncolored() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(&state, &item("notes.qqq", FileType::File, 0)).text_color,
            None
        );
        assert_eq!(
            decorate(&state, &item("noext", FileType::File, 0)).text_color,
            None
        );
        // 拡張子付きのディレクトリ（`foo.zip\`）は書庫ではないので色を付けない。
        assert_eq!(
            decorate(&state, &item("foo.zip", FileType::Directory, 0)).text_color,
            None
        );
    }

    #[test]
    fn hidden_items_are_dimmed_but_parent_dir_is_not() {
        const HIDDEN: u32 = 0x2;
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert!(decorate(&state, &item("secret.txt", FileType::File, HIDDEN)).dimmed);
        assert!(!decorate(&state, &item("plain.txt", FileType::File, 0)).dimmed);
        // `..` は親の属性を持ち得るが、装飾の対象にしない。
        let parent = decorate(&state, &item("..", FileType::ParentDir, HIDDEN));
        assert!(!parent.dimmed);
        assert_eq!(parent.text_color, None);
    }

    #[test]
    fn hidden_dimming_survives_disabled_coloring() {
        // `enabled=false` は色分けだけを切る。淡色表示は独立した設定なので残る。
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                enabled: Some(false),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        assert_eq!(
            decorate(&state, &item("setup.exe", FileType::File, 0)).text_color,
            None
        );
        assert!(decorate(&state, &item("secret.txt", FileType::File, 0x2)).dimmed);
    }

    #[test]
    fn dim_hidden_can_be_turned_off_alone() {
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                dim_hidden: Some(false),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        assert!(!decorate(&state, &item("secret.txt", FileType::File, 0x2)).dimmed);
        // 色分けのほうは生きている。
        assert!(
            decorate(&state, &item("setup.exe", FileType::File, 0))
                .text_color
                .is_some()
        );
    }

    #[test]
    fn high_contrast_disables_both_axes() {
        // #905: ハイコントラストでは独自色も淡色化も入れない（設定が有効でも）。
        // ハイコントラスト黒（既定の「ハイコントラスト #1」相当）を与える。
        let hc = ColorTokens::high_contrast(SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        });
        let state = FileColorState::new();
        state.refresh(&hc, &default_config());
        assert_eq!(
            decorate(&state, &item("setup.exe", FileType::File, 0)).text_color,
            None
        );
        assert!(!decorate(&state, &item("secret.txt", FileType::File, 0x2)).dimmed);
    }

    #[test]
    fn config_override_replaces_only_that_group() {
        let mut light = BTreeMap::new();
        light.insert("executable".to_string(), "#123456".to_string());
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                light: Some(light),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let table = FileColorTable::build(&tokens(false), &config);
        assert_eq!(
            table.color_for_extension("exe"),
            Some(to_colorref(0x123456))
        );
        // 書いていないグループは既定のまま。
        assert_eq!(
            table.color_for_extension("zip"),
            Some(to_colorref(DEFAULT_COLORS[1].1))
        );
    }

    #[test]
    fn broken_override_entries_do_not_take_down_the_rest() {
        // 壊れた 1 行で表全体が空になったり、既定へ総崩れしたりしないこと。
        let mut light = BTreeMap::new();
        light.insert("executable".to_string(), "not-a-color".to_string());
        light.insert("nonexistent-group".to_string(), "#FFFFFF".to_string());
        light.insert("archive".to_string(), "#654321".to_string());
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                light: Some(light),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let table = FileColorTable::build(&tokens(false), &config);
        // 読めない色のグループは既定へ倒れる。
        assert_eq!(
            table.color_for_extension("exe"),
            Some(to_colorref(DEFAULT_COLORS[0].1))
        );
        // 正しく書けた別グループは反映される。
        assert_eq!(
            table.color_for_extension("zip"),
            Some(to_colorref(0x654321))
        );
    }

    /// `parse_hex_rgb` / `to_colorref` の綴りの受け付け方そのものは、実装のある
    /// `theme::color_tokens` 側で固定してある（#1430 で共有した）。ここは**この モジュール固有の
    /// `colorref_to_rgb` との往復**だけを見る。
    #[test]
    fn colorref_conversion_round_trips() {
        // COLORREF は 0x00BBGGRR。R と B を取り違えると赤と青が入れ替わる。
        assert_eq!(to_colorref(0xFF0000), COLORREF(0x0000_00FF));
        assert_eq!(to_colorref(0x0000FF), COLORREF(0x00FF_0000));
        for rgb in [0x000000, 0xFFFFFF, 0x123456, 0xA1B2C3] {
            assert_eq!(colorref_to_rgb(to_colorref(rgb)), rgb);
        }
    }

    #[test]
    fn dark_surface_detection_matches_theme() {
        assert!(!is_dark_surface(tokens(false).layer_fill_default));
        assert!(is_dark_surface(tokens(true).layer_fill_default));
    }

    #[test]
    fn refresh_swaps_colors_for_live_decorators() {
        // テーマ変更でモデルを組み直さずに済むこと（装飾器は Arc 共有の表を見る）。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let decorator = state.decorator();
        let mut before = ItemRoles::default();
        decorator.decorate(&item("setup.exe", FileType::File, 0), &mut before);

        state.refresh(&tokens(true), &default_config());
        let mut after = ItemRoles::default();
        decorator.decorate(&item("setup.exe", FileType::File, 0), &mut after);

        assert!(before.text_color.is_some() && after.text_color.is_some());
        assert_ne!(before.text_color, after.text_color);
    }

    // --- 偽装名の警告色（#1372） ---------------------------------------------

    /// そのテーマでの警告色（`ItemRoles::text_color` に入る生値）。
    fn warning(dark: bool) -> Option<u32> {
        let (light_rgb, dark_rgb) = SUSPICIOUS_COLOR;
        Some(to_colorref(if dark { dark_rgb } else { light_rgb }).0)
    }

    /// `# [file_colors]` ブロック**の中**から `# <key> = "#RRGGBB"` を読む。
    ///
    /// `documented_colors` と同じくヘッダーからブロックを切り出す。example 全体を総なめに
    /// すると、将来別のセクションに同名のキーが現れたとき `[file_colors]` の行が古いままでも
    /// テストが通ってしまう＝drift 検出が危険側へ空回りする。
    ///
    /// ブロックの終わりは「コメントでない行」か「次の `# [...]` ヘッダー」。説明文の行や
    /// 区切りの `#` 単独行は読み飛ばす（`documented_colors` が `=` の無い行で打ち切るのとは
    /// 違い、こちらのブロックには散文が挟まっている）。値の後ろにコメントが続いても
    /// 拾えるよう、引用符の中だけを見る。
    fn documented_scalar_color(key: &str) -> u32 {
        let example = include_str!("../../../config.toml.example");
        let mut inside = false;
        for line in example.lines() {
            let line = line.trim_end();
            if line == "# [file_colors]" {
                inside = true;
                continue;
            }
            if !inside {
                continue;
            }
            if !line.starts_with('#') || line.starts_with("# [") {
                break;
            }
            let Some(body) = line.strip_prefix("# ") else {
                continue;
            };
            let Some((name, value)) = body.split_once('=') else {
                continue;
            };
            if name.trim() != key {
                continue;
            }
            let quoted = value
                .split('"')
                .nth(1)
                .unwrap_or_else(|| panic!("example の {key} 行に引用符付きの色が無い: {line}"));
            return parse_hex_rgb(quoted)
                .unwrap_or_else(|| panic!("example の {key} 行が読めない: {line}"));
        }
        panic!("example の [file_colors] ブロックに {key} の行が無い");
    }

    #[test]
    fn config_example_documents_the_warning_color() {
        // グループ色と同じく、既定を変えたのに example が古いまま、という drift を止める。
        assert_eq!(
            documented_scalar_color("suspicious_light"),
            SUSPICIOUS_COLOR.0
        );
        assert_eq!(
            documented_scalar_color("suspicious_dark"),
            SUSPICIOUS_COLOR.1
        );
    }

    #[test]
    fn suspicious_names_get_the_warning_color() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        // 3 つの規則それぞれが実際に色まで届くこと（domain の判定が通っていても、
        // 装飾器が `suspicion` を呼んでいなければここで落ちる）。
        for name in [
            "photo\u{202E}gnp.exe",
            "document.txt          .exe",
            "invoice.pdf.exe",
        ] {
            assert_eq!(
                decorate(&state, &item(name, FileType::File, 0)).text_color,
                warning(false),
                "{name} が警告色にならない"
            );
        }
    }

    #[test]
    fn the_warning_outranks_the_extension_color() {
        // `invoice.pdf.exe` は実行ファイルでもある。ここで実行ファイル色が出ると
        // 「実行ファイルだと分かる形で表示されている」ことになり、警告の意味が消える。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let executable = to_colorref(DEFAULT_COLORS[0].1).0;
        let colored = decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color;
        assert_eq!(colored, warning(false));
        assert_ne!(colored, Some(executable));
    }

    #[test]
    fn the_warning_follows_the_theme() {
        let state = FileColorState::new();
        for dark in [false, true] {
            state.refresh(&tokens(dark), &default_config());
            assert_eq!(
                decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
                warning(dark),
                "dark={dark} で警告色がテーマに追随しない"
            );
        }
    }

    #[test]
    fn suspicious_directories_are_warned_by_name_only() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        // 双方向制御文字はフォルダー名でも表示順を壊すので警告する。
        assert_eq!(
            decorate(&state, &item("資料\u{202E}", FileType::Directory, 0)).text_color,
            warning(false)
        );
        // 拡張子由来の規則はフォルダーには当てない（中身の種別を表さないため）。
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::Directory, 0)).text_color,
            None
        );
    }

    #[test]
    fn parent_dir_is_never_warned() {
        // `..` は隣接フォルダーの入口で、名前も属性も親のものが入り得る。早期 return を
        // 警告より後ろへ動かすとここで落ちる。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(
                &state,
                &item_at("photo\u{202E}gnp.exe", "C:\\dir", FileType::ParentDir, 0)
            )
            .text_color,
            None
        );
    }

    #[test]
    fn ordinary_names_keep_their_group_color() {
        // 逆向きの守り: 警告を足したことで普通のファイルの色が変わってはいけない。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(&state, &item("report.pdf", FileType::File, 0)).text_color,
            Some(to_colorref(DEFAULT_COLORS[5].1).0) // Document
        );
        assert_eq!(
            decorate(&state, &item("setup.exe", FileType::File, 0)).text_color,
            Some(to_colorref(DEFAULT_COLORS[0].1).0) // Executable
        );
    }

    #[test]
    fn the_warning_survives_disabled_coloring() {
        // 装飾（拡張子別色分け）を切っても、誤実行を防ぐための警告は残る。
        // `dim_hidden` と同じ独立性——`enabled` の早期 return より手前で解決している。
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                enabled: Some(false),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
            warning(false)
        );
        // 普通の実行ファイルは無色（色分けは確かに切れている）。
        assert_eq!(
            decorate(&state, &item("setup.exe", FileType::File, 0)).text_color,
            None
        );
    }

    #[test]
    fn the_warning_can_be_turned_off_alone() {
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                warn_suspicious_names: Some(false),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        // 警告は消え、拡張子グループの色（実行ファイル）へ戻る。
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
            Some(to_colorref(DEFAULT_COLORS[0].1).0)
        );
        // 拡張子を持たない偽装名は完全に無色。
        assert_eq!(
            decorate(&state, &item("資料\u{202E}", FileType::Directory, 0)).text_color,
            None
        );
    }

    #[test]
    fn high_contrast_drops_the_warning_too() {
        // #905 と同じ判断。ハイコントラストは色ではなく形で区別する配色なので、
        // 警告色を混ぜてもコントラストを崩すだけで何も伝わらない。
        let hc = ColorTokens::high_contrast(SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        });
        let state = FileColorState::new();
        state.refresh(&hc, &default_config());
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
            None
        );
    }

    #[test]
    fn warning_color_override_applies_per_theme() {
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                suspicious_light: Some("#123456".to_string()),
                suspicious_dark: Some("#654321".to_string()),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        for (dark, expected) in [(false, 0x123456), (true, 0x654321)] {
            state.refresh(&tokens(dark), &config);
            assert_eq!(
                decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
                Some(to_colorref(expected).0),
                "dark={dark} で上書きが効かない"
            );
        }
    }

    #[test]
    fn broken_warning_color_falls_back_instead_of_silencing_the_warning() {
        // 設定の書き損じで安全機能が黙るのが最悪。読めない色は既定へ倒し、警告は出し続ける。
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                suspicious_light: Some("not-a-color".to_string()),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
            warning(false)
        );
    }

    #[test]
    fn hidden_suspicious_items_are_dimmed_and_still_warned() {
        // 警告と `dimmed` は別のフィールド。早期 return で警告を返すと淡色化が落ちる。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let roles = decorate(&state, &item("invoice.pdf.exe", FileType::File, 0x2));
        assert_eq!(roles.text_color, warning(false));
        assert!(roles.dimmed);
    }

    #[test]
    fn the_warning_defaults_to_on_through_the_decorator() {
        // `[file_colors]` セクションはあるが警告のキーが無い旧 config。アクセサ単体の既定
        // （`test_suspicious_name_warning_defaults_to_on`）とは別に、**装飾器まで通して**
        // 既定 ON を固定する。
        let config = AppConfig {
            file_colors: Some(FileColorConfig::default()),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
            warning(false)
        );
    }

    #[test]
    fn non_directory_file_types_go_through_the_extension_rules() {
        // `FileItem::is_dir()` は `Directory` のみ真。書庫・シンボリックリンク・シェル
        // 名前空間の項目は「ファイル」として拡張子規則に掛かる（拡張子別色分けと同じ扱い）。
        // `is_dir()` を `FileType::is_dir()`（`ParentDir` も含む）へ取り違えると変わる。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        for file_type in [
            FileType::Archive,
            FileType::Symlink,
            FileType::ShellNamespace,
            FileType::Unknown,
        ] {
            assert_eq!(
                decorate(&state, &item("invoice.pdf.exe", file_type, 0)).text_color,
                warning(false),
                "{file_type:?} が拡張子規則の対象になっていない"
            );
        }
    }

    #[test]
    fn flat_id_filesystems_are_warned_by_display_name() {
        // 拡張子別色分けと同じ穴（PR#1285 レビュー P2）を警告側でも塞ぐ。判定材料は
        // `path` ではなく実名——`gdrive://` の不透明 ID には偽装名が現れない。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(
                &state,
                &item_at("invoice.pdf.exe", "gdrive://1a2B3c4D5e", FileType::File, 0)
            )
            .text_color,
            warning(false)
        );
    }

    // ============================================================
    // 更新日時の経過時間による色分け（#1416）
    // ============================================================

    /// 帯どうしに要求する CIELAB の色差（ΔE76）。「隣の帯と見分けが付く」の門。
    ///
    /// hot→cold のランプは隣接帯の**色相が近いのが正しい**ので、#1372 の警告色が使う
    /// 色相距離の門は流用できない（流用すると 4 帯を虹色に散らすことを強いられ、
    /// 「どちらが新しいか」が読めなくなる）。25 は「並べて置けば別の色だと分かる」の目安。
    const MIN_BAND_DELTA_E: f64 = 25.0;

    /// 経過時間の色分けだけを有効にした設定（他の軸は既定のまま）。
    fn age_config() -> AppConfig {
        AppConfig {
            file_colors: Some(FileColorConfig {
                age_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// 帯の既定色（`ItemRoles::modified_color` と同じ `COLORREF` の生値）。
    fn age_color(band: AgeBand, dark: bool) -> Option<u32> {
        let (_, light_rgb, dark_rgb) = DEFAULT_AGE_COLORS[band.index()];
        Some(to_colorref(if dark { dark_rgb } else { light_rgb }).0)
    }

    /// 更新日時が「今から `elapsed` 前」の項目。
    fn aged_item(name: &str, elapsed: Duration) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\dir\\{name}")),
            FileType::File,
            0,
            Some(SystemTime::now() - elapsed),
            0,
        )
    }

    /// sRGB（`0xRRGGBB`）を CIELAB（D65・2°）へ。逆ガンマは [`relative_luminance`] と同じ。
    fn lab(rgb: u32) -> [f64; 3] {
        let channel = |shift: u32| {
            let c = ((rgb >> shift) & 0xFF) as f64 / 255.0;
            if c <= 0.040_45 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        let (r, g, b) = (channel(16), channel(8), channel(0));
        let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.950_47;
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.088_83;
        let f = |t: f64| {
            if t > 0.008_856 {
                t.cbrt()
            } else {
                7.787 * t + 16.0 / 116.0
            }
        };
        let (fx, fy, fz) = (f(x), f(y), f(z));
        [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
    }

    /// CIELAB の色差（ΔE76）。
    fn delta_e(a: u32, b: u32) -> f64 {
        let (la, lb) = (lab(a), lab(b));
        ((la[0] - lb[0]).powi(2) + (la[1] - lb[1]).powi(2) + (la[2] - lb[2]).powi(2)).sqrt()
    }

    #[test]
    fn age_bands_split_at_the_documented_boundaries() {
        // 境界そのものは純関数で押さえる。装飾器越しに測ると `SystemTime::now()` を 2 回
        // （項目の組み立てと `decorate`）呼ぶことになり、境界ちょうどの経過時間は必ず
        // 数マイクロ秒はみ出して隣の帯へ落ちる＝負荷次第で色が変わる検査になる。
        let h = |hours: u64| Duration::from_secs(hours * 60 * 60);
        for (elapsed, expected) in [
            (Duration::ZERO, AgeBand::Day),
            (h(23), AgeBand::Day),
            // 境界ちょうどは新しい側（「24 時間以内」に 24 時間を含む）。
            (h(24), AgeBand::Day),
            (h(24) + Duration::from_secs(1), AgeBand::Week),
            (h(24 * 7), AgeBand::Week),
            (h(24 * 7) + Duration::from_secs(1), AgeBand::Month),
            (h(24 * 30), AgeBand::Month),
            (h(24 * 30) + Duration::from_secs(1), AgeBand::Older),
            (h(24 * 365 * 10), AgeBand::Older),
        ] {
            assert_eq!(
                AgeBand::of(elapsed),
                expected,
                "経過 {elapsed:?} の帯が違う"
            );
        }
    }

    #[test]
    fn each_band_paints_the_modified_column() {
        // 帯の代表値は境界から十分離しておく（上のテストが境界を持つ）。
        //
        // **両テーマを `FileColorTable::build` に通す**。定数表どうしを比べるだけだと、
        // `resolve_age_colors` の `if dark { .. } else { .. }` を取り違えてもコントラストの門
        // （定数表しか見ない）ごと素通りし、ダークの下地にライト用の暗い色が乗る
        // （セルフレビュー medium）。
        for dark in [false, true] {
            let state = FileColorState::new();
            state.refresh(&tokens(dark), &age_config());
            for (hours, band) in [
                (1, AgeBand::Day),
                (24 * 3, AgeBand::Week),
                (24 * 15, AgeBand::Month),
                (24 * 100, AgeBand::Older),
            ] {
                let roles = decorate(
                    &state,
                    &aged_item("a.txt", Duration::from_secs(hours * 3600)),
                );
                assert_eq!(
                    roles.modified_color,
                    age_color(band, dark),
                    "{hours} 時間前が {band:?}（dark={dark}）で塗られていない"
                );
            }
        }
    }

    #[test]
    fn an_age_override_applies_per_theme() {
        // 上書きの解決もテーマを跨がない。`resolve_age_colors` が引くマップを取り違えると、
        // ライトに書いた色がダークでも出る（またはその逆）。
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                age_colors: Some(true),
                age_light: Some(BTreeMap::from([("day".to_string(), "#123456".to_string())])),
                age_dark: Some(BTreeMap::from([("day".to_string(), "#ABCDEF".to_string())])),
                ..Default::default()
            }),
            ..Default::default()
        };
        let state = FileColorState::new();
        for (dark, expected) in [(false, 0x123456), (true, 0xABCDEF)] {
            state.refresh(&tokens(dark), &config);
            assert_eq!(
                decorate(&state, &aged_item("a.txt", Duration::from_secs(3600))).modified_color,
                Some(to_colorref(expected).0),
                "dark={dark} で別テーマの上書きを引いている"
            );
        }
    }

    #[test]
    fn the_age_color_never_lands_on_the_name() {
        // 名前列は拡張子色（#865）／偽装名の警告（#1372）の領分。ロールを取り違えると、
        // 経過時間の色が名前を上書きして拡張子の区別が消える。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &age_config());
        let roles = decorate(&state, &aged_item("setup.exe", Duration::from_secs(3600)));
        let executable = to_colorref(DEFAULT_COLORS[0].1).0;
        assert_eq!(roles.text_color, Some(executable), "名前が拡張子色でない");
        assert_eq!(roles.modified_color, age_color(AgeBand::Day, false));
        assert_ne!(
            roles.text_color, roles.modified_color,
            "名前と更新日時が同じ色になっている（ロールを取り違えた）"
        );
    }

    #[test]
    fn a_future_timestamp_is_treated_as_the_newest_band() {
        // クロック差や、書庫・クラウドが申告する未来の日時。`duration_since` が `Err` を返す
        // 側へ倒れるので、扱いを決めておかないと「最も古い」と真逆に伝わる。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &age_config());
        let future = FileItem::new(
            "tomorrow.txt".to_string(),
            PathBuf::from("C:\\dir\\tomorrow.txt"),
            FileType::File,
            0,
            Some(SystemTime::now() + Duration::from_secs(24 * 3600)),
            0,
        );
        assert_eq!(
            decorate(&state, &future).modified_color,
            age_color(AgeBand::Day, false)
        );
    }

    #[test]
    fn an_item_without_a_timestamp_gets_no_age_color() {
        // 更新日時を供給しない FS・個々の項目（列は `----`）。色だけ付くと、
        // 値が無いセルが「ある帯に属している」ように見える。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &age_config());
        assert_eq!(
            decorate(&state, &item("a.txt", FileType::File, 0)).modified_color,
            None
        );
    }

    #[test]
    fn the_parent_entry_gets_no_age_color() {
        // `..` は隣接フォルダーの入口で、更新日時列も空（#1274 / #1103 と同型）。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &age_config());
        let mut parent = aged_item("..", Duration::from_secs(3600));
        parent.file_type = FileType::ParentDir;
        assert_eq!(decorate(&state, &parent).modified_color, None);
    }

    #[test]
    fn directories_are_colored_by_age_too() {
        // 拡張子色はディレクトリに付けないが、経過時間は「いつ触ったか」でありフォルダーにも
        // 意味がある（更新日時列にも値が出ている）。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &age_config());
        let mut dir = aged_item("work", Duration::from_secs(3600));
        dir.file_type = FileType::Directory;
        assert_eq!(
            decorate(&state, &dir).modified_color,
            age_color(AgeBand::Day, false)
        );
    }

    #[test]
    fn age_colors_are_off_unless_asked_for() {
        // 既定はオプトイン。対象が全ファイルなので、既定で入ると一覧の見た目が全行変わる。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(&state, &aged_item("a.txt", Duration::from_secs(3600))).modified_color,
            None
        );
    }

    #[test]
    fn the_two_color_axes_switch_independently() {
        // 乗る列が別（名前列 / 更新日時列）なので、片方を切ってももう片方は残る。
        let aged = aged_item("setup.exe", Duration::from_secs(3600));
        // 拡張子色を切って経過時間だけ有効に。
        let ext_off = AppConfig {
            file_colors: Some(FileColorConfig {
                enabled: Some(false),
                warn_suspicious_names: Some(false),
                age_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &ext_off);
        let roles = decorate(&state, &aged);
        assert_eq!(roles.text_color, None, "拡張子色が残っている");
        assert_eq!(roles.modified_color, age_color(AgeBand::Day, false));
        // 逆向き: 経過時間を切っても拡張子色は残る（既定の組み合わせ）。
        state.refresh(&tokens(false), &default_config());
        let roles = decorate(&state, &aged);
        assert_eq!(roles.text_color, Some(to_colorref(DEFAULT_COLORS[0].1).0));
        assert_eq!(roles.modified_color, None, "経過時間の色が残っている");
    }

    #[test]
    fn high_contrast_drops_the_age_colors_too() {
        // #905 と同じ判断。ハイコントラストは色ではなく形で区別する配色。
        let hc = ColorTokens::high_contrast(SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        });
        let state = FileColorState::new();
        state.refresh(&hc, &age_config());
        assert_eq!(
            decorate(&state, &aged_item("a.txt", Duration::from_secs(3600))).modified_color,
            None
        );
    }

    #[test]
    fn age_light_and_dark_resolve_to_different_colors() {
        for band in AgeBand::ALL {
            assert_ne!(
                age_color(band, false),
                age_color(band, true),
                "{band:?} でテーマが切り替わっていない"
            );
        }
    }

    #[test]
    fn a_broken_age_override_only_drops_its_own_band() {
        // `[file_colors.light]` と同じ規約。1 行の書き損じで機能ごと落とさない。
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                age_colors: Some(true),
                age_light: Some(BTreeMap::from([
                    ("day".to_string(), "not a color".to_string()),
                    ("week".to_string(), "#123456".to_string()),
                    ("bogus".to_string(), "#654321".to_string()),
                ])),
                ..Default::default()
            }),
            ..Default::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        // 読めない色の帯は既定へ。
        assert_eq!(
            decorate(&state, &aged_item("a.txt", Duration::from_secs(3600))).modified_color,
            age_color(AgeBand::Day, false)
        );
        // 読める上書きは効く。
        assert_eq!(
            decorate(
                &state,
                &aged_item("a.txt", Duration::from_secs(3 * 24 * 3600))
            )
            .modified_color,
            Some(to_colorref(0x123456).0)
        );
        // 未知の帯名は無視され、他の帯を壊さない。
        assert_eq!(
            decorate(
                &state,
                &aged_item("a.txt", Duration::from_secs(100 * 24 * 3600))
            )
            .modified_color,
            age_color(AgeBand::Older, false)
        );
    }

    #[test]
    fn every_band_has_a_default_color_on_both_themes() {
        // 帯を 1 つ足して既定色の行を書き忘れると、その帯だけ黒（`COLORREF(0)`）で塗られる
        // ——`resolve_age_colors` は配列を 0 で初期化するので、抜けは色として現れる。
        assert_eq!(DEFAULT_AGE_COLORS.len(), AgeBand::ALL.len());
        for (i, band) in AgeBand::ALL.into_iter().enumerate() {
            assert_eq!(DEFAULT_AGE_COLORS[i].0, band, "既定色の並びが ALL と違う");
            assert_eq!(band.index(), i, "index() が ALL の位置と違う");
            assert_eq!(AgeBand::parse(band.as_str()), Some(band));
        }
        assert_eq!(AgeBand::parse("bogus"), None);
    }

    #[test]
    fn default_age_colors_are_readable_on_both_themes() {
        // #865 の既定色と同じ門（WCAG 2.1 本文基準）。更新日時列も本文なので基準は同じ。
        for dark in [false, true] {
            let bg = colorref_to_rgb(tokens(dark).layer_fill_default);
            for (band, light_rgb, dark_rgb) in DEFAULT_AGE_COLORS {
                let rgb = if dark { *dark_rgb } else { *light_rgb };
                let ratio = contrast_ratio(rgb, bg);
                assert!(
                    ratio >= MIN_CONTRAST_RATIO,
                    "{} の {} 既定色 #{rgb:06X} のコントラストが {ratio:.2}:1 しかない",
                    band.as_str(),
                    if dark { "ダーク" } else { "ライト" }
                );
            }
        }
    }

    #[test]
    fn age_bands_are_mutually_distinguishable() {
        // ランプは隣接帯の色相が近いのが正しいので、門は色相距離ではなく色差（ΔE76）。
        // ここを緩めると「1 週間以内と 1 か月以内が同じ色に見える」が通ってしまう。
        //
        // **通常の文字色（`text_primary`）も同じ集合に入れる**。帯どうしだけを比べると、
        // ある帯が「色分けを切ったときの色」とほぼ同じでも門を通り、その帯だけ何も伝わらない
        // 状態になる（セルフレビュー low）。灰色寄りの `older` がいちばん近いので、そこが門。
        for dark in [false, true] {
            let theme = if dark { "ダーク" } else { "ライト" };
            let mut colors: Vec<(&str, u32)> = DEFAULT_AGE_COLORS
                .iter()
                .map(|(band, light, dk)| (band.as_str(), if dark { *dk } else { *light }))
                .collect();
            colors.push((
                "（通常の文字色）",
                colorref_to_rgb(tokens(dark).text_primary),
            ));
            for (i, (name_a, a)) in colors.iter().enumerate() {
                for (name_b, b) in &colors[i + 1..] {
                    let d = delta_e(*a, *b);
                    assert!(
                        d >= MIN_BAND_DELTA_E,
                        "{name_a} と {name_b} の{theme}既定色が ΔE {d:.1} しか離れていない"
                    );
                }
            }
        }
    }

    #[test]
    fn config_example_documents_the_current_age_defaults() {
        // #865 の色表と同じ drift 検出を経過時間の帯にも掛ける。
        for (section, dark) in [("age_light", false), ("age_dark", true)] {
            let documented = documented_colors(section);
            let actual: BTreeMap<String, u32> = DEFAULT_AGE_COLORS
                .iter()
                .map(|(b, light, dk)| (b.as_str().to_string(), if dark { *dk } else { *light }))
                .collect();
            assert_eq!(
                documented, actual,
                "config.toml.example の [file_colors.{section}] が既定色と食い違う"
            );
        }
    }

    // --- 属性による色分け（#1438） -----------------------------------------

    /// Win32 の属性ビット。テストが読み手として値を持ち、実装（`FileAttrKind::bit`）が
    /// `windows` クレートの定数から取る値と一致することを `attribute_bits_match_win32` で突き合わせる。
    const READONLY: u32 = 0x0000_0001;
    const HIDDEN_BIT: u32 = 0x0000_0002;
    const SYSTEM: u32 = 0x0000_0004;
    const ARCHIVE_BIT: u32 = 0x0000_0020;
    const COMPRESSED: u32 = 0x0000_0800;
    const ENCRYPTED: u32 = 0x0000_4000;

    /// 属性の色分けだけを有効にした設定（規則は内蔵既定）。
    fn attr_config() -> AppConfig {
        AppConfig {
            file_colors: Some(FileColorConfig {
                attribute_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// 属性の色分けを有効にし、規則を明示した設定。
    fn attr_config_with(rules: Vec<AttributeRuleConfig>) -> AppConfig {
        AppConfig {
            file_colors: Some(FileColorConfig {
                attribute_colors: Some(true),
                attribute_rules: Some(rules),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn rule(attr: &str, light: Option<&str>, dark: Option<&str>) -> AttributeRuleConfig {
        AttributeRuleConfig {
            attr: Some(attr.to_string()),
            light: light.map(str::to_string),
            dark: dark.map(str::to_string),
        }
    }

    /// 属性の既定色（`ItemRoles::text_color` と同じ `COLORREF` の生値）。
    fn attr_color(dark: bool) -> Option<u32> {
        let (light_rgb, dark_rgb) = DEFAULT_ATTRIBUTE_COLOR;
        Some(to_colorref(if dark { dark_rgb } else { light_rgb }).0)
    }

    #[test]
    fn attribute_bits_match_win32() {
        // `FileAttrKind::bit` は `windows` クレートの定数から取る。綴りを取り違えても
        // コンパイルは通る（どれも同じ型の定数）ので、値そのものを突き合わせる。
        let pairs = [
            (FileAttrKind::ReadOnly, READONLY),
            (FileAttrKind::Hidden, HIDDEN_BIT),
            (FileAttrKind::System, SYSTEM),
            (FileAttrKind::Archive, ARCHIVE_BIT),
            (FileAttrKind::Compressed, COMPRESSED),
            (FileAttrKind::Encrypted, ENCRYPTED),
        ];
        for (kind, expected) in pairs {
            assert_eq!(
                kind.bit(),
                expected,
                "{} のビットが Win32 の値と違う",
                kind.as_str()
            );
        }
        assert_eq!(pairs.len(), FileAttrKind::ALL.len(), "属性が増減している");
    }

    #[test]
    fn attribute_names_round_trip() {
        for kind in FileAttrKind::ALL {
            assert_eq!(FileAttrKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(FileAttrKind::parse("directory"), None);
        assert_eq!(
            FileAttrKind::parse("ReadOnly"),
            None,
            "綴りは大小を区別する"
        );
    }

    #[test]
    fn attribute_color_is_distinct_from_every_group_color() {
        // 属性色は名前列で拡張子グループの色を置き換える。同系色にすると「緑の名前」が
        // 画像なのか属性付きなのか読めなくなるので、警告色（#1372）と同じ門を通す。
        // 既定色を変えるときはここが門になる。
        for dark in [false, true] {
            let attribute = if dark {
                DEFAULT_ATTRIBUTE_COLOR.1
            } else {
                DEFAULT_ATTRIBUTE_COLOR.0
            };
            let attribute_hue = hue_degrees(attribute)
                .unwrap_or_else(|| panic!("属性色 #{attribute:06X} が無彩色で色相を持たない"));
            let warning = if dark {
                SUSPICIOUS_COLOR.1
            } else {
                SUSPICIOUS_COLOR.0
            };
            let others = DEFAULT_COLORS
                .iter()
                .map(|(group, light_rgb, dark_rgb)| {
                    (group.as_str(), if dark { *dark_rgb } else { *light_rgb })
                })
                .chain(std::iter::once(("偽装名の警告", warning)));
            for (label, fg) in others {
                let Some(other_hue) = hue_degrees(fg) else {
                    continue;
                };
                let distance = hue_distance(attribute_hue, other_hue);
                assert!(
                    distance >= MIN_WARNING_HUE_DISTANCE,
                    "属性色 #{attribute:06X}（色相 {attribute_hue:.0}°）は {label} の {} 用色 #{fg:06X}（{other_hue:.0}°）と {distance:.0}° しか離れていない",
                    if dark { "ダーク" } else { "ライト" },
                );
            }
        }
    }

    #[test]
    fn attribute_colors_are_off_unless_asked_for() {
        // 既定オフ。名前列で拡張子色を上書きする軸なので、勝手に入ると既存の色の意味が変わる。
        assert!(!AppConfig::default().attribute_colors_enabled());
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let roles = decorate(&state, &item("readme.unknownext", FileType::File, READONLY));
        assert_eq!(roles.text_color, None);
    }

    #[test]
    fn the_default_rules_paint_readonly_and_system() {
        for dark in [false, true] {
            let state = FileColorState::new();
            state.refresh(&tokens(dark), &attr_config());
            for bit in [READONLY, SYSTEM] {
                let roles = decorate(&state, &item("notes.unknownext", FileType::File, bit));
                assert_eq!(
                    roles.text_color,
                    attr_color(dark),
                    "属性 {bit:#x} に既定色が付かない"
                );
            }
        }
    }

    #[test]
    fn attributes_outside_the_default_rules_are_not_painted() {
        // アーカイブ属性はほぼ全ファイルに立っており、隠しは淡色表示が受け持つ。
        // 既定の規則に入れると、一覧の大半が属性色になるか、表し方が二重になる。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &attr_config());
        for bit in [ARCHIVE_BIT, HIDDEN_BIT, COMPRESSED, ENCRYPTED] {
            let roles = decorate(&state, &item("notes.unknownext", FileType::File, bit));
            assert_eq!(
                roles.text_color, None,
                "属性 {bit:#x} が既定の規則で塗られている"
            );
        }
    }

    #[test]
    fn the_attribute_color_outranks_the_extension_color() {
        // 拡張子色が勝つと、属性を出すために設定を入れた利用者に何も見えない。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &attr_config());
        let plain = decorate(&state, &item("setup.exe", FileType::File, 0));
        assert!(plain.text_color.is_some(), "前提: exe には拡張子色が付く");
        let readonly = decorate(&state, &item("setup.exe", FileType::File, READONLY));
        assert_eq!(readonly.text_color, attr_color(false));
        assert_ne!(readonly.text_color, plain.text_color);
    }

    #[test]
    fn the_warning_outranks_the_attribute_color() {
        // 偽装名は誤実行を防ぐための表示で、属性より上。属性色で塗ってしまうと
        // 「読み取り専用なだけの普通のファイル」に見える。
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                attribute_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let roles = decorate(&state, &item("invoice.pdf.exe", FileType::File, READONLY));
        assert_eq!(roles.text_color, Some(to_colorref(SUSPICIOUS_COLOR.0).0));
    }

    #[test]
    fn a_readonly_directory_is_not_painted() {
        // **フォルダーの `READONLY` は「読み取り専用」ではなく「カスタム表示あり
        // （`desktop.ini`）」の印**。実測（開発機・2026-09-05）でユーザープロファイル直下は
        // 62 フォルダー中 13 がこのビットを持ち、Desktop / Documents / Downloads / Pictures /
        // OneDrive が並ぶ。当てると最もよく開くフォルダーが軒並み属性色になる。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &attr_config());
        let dir = decorate(&state, &item("Documents", FileType::Directory, READONLY));
        assert_eq!(dir.text_color, None);
        // ファイルの `READONLY` は言葉どおりの意味なので当たる（除外はフォルダーだけ）。
        let file = decorate(&state, &item("a.unknownext", FileType::File, READONLY));
        assert_eq!(file.text_color, attr_color(false));
    }

    #[test]
    fn a_skipped_rule_does_not_stop_the_scan() {
        // `readonly` を先頭に書いたフォルダーで走査を打ち切ると、2 本目以降が効かなくなる。
        let config = attr_config_with(vec![
            rule("readonly", Some("#111111"), None),
            rule("system", Some("#222222"), None),
        ]);
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let dir = decorate(&state, &item("d", FileType::Directory, READONLY | SYSTEM));
        assert_eq!(dir.text_color, Some(to_colorref(0x222222).0));
    }

    #[test]
    fn directories_get_the_attribute_color_but_the_parent_entry_does_not() {
        // 拡張子色分けと違ってフォルダーを除外しない（システムフォルダー・読み取り専用
        // フォルダーは属性そのものに意味がある）。`..` はどの装飾の対象にもしない。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &attr_config());
        let dir = decorate(
            &state,
            &item("System Volume Information", FileType::Directory, SYSTEM),
        );
        assert_eq!(dir.text_color, attr_color(false));
        let parent = decorate(&state, &item("..", FileType::ParentDir, SYSTEM));
        assert_eq!(parent.text_color, None);
    }

    #[test]
    fn items_without_attributes_are_untouched() {
        // クラウド・書庫・SFTP は属性を持たず 0 を入れる（`filesystem_requirements.md`）。
        // ビット判定が「0 にも当たる」形だと、それらの FS で一覧が丸ごと属性色になる。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &attr_config());
        let roles = decorate(&state, &item_at("doc", "gdrive://xyz", FileType::File, 0));
        assert_eq!(roles.text_color, None);
    }

    #[test]
    fn the_first_matching_rule_wins() {
        // 並びが評価順。後ろの規則が勝つと、利用者が書いた順序に意味が無くなる。
        let config = attr_config_with(vec![
            rule("system", Some("#112233"), None),
            rule("readonly", Some("#445566"), None),
        ]);
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let both = decorate(
            &state,
            &item("a.unknownext", FileType::File, READONLY | SYSTEM),
        );
        assert_eq!(both.text_color, Some(to_colorref(0x112233).0));
        let only_readonly = decorate(&state, &item("a.unknownext", FileType::File, READONLY));
        assert_eq!(only_readonly.text_color, Some(to_colorref(0x445566).0));
    }

    #[test]
    fn written_rules_replace_the_built_in_ones() {
        // 継ぎ足しにすると「書いた規則がどこへ入るか」を利用者が決められない。
        let config = attr_config_with(vec![rule("compressed", Some("#0000FF"), None)]);
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let compressed = decorate(&state, &item("a.unknownext", FileType::File, COMPRESSED));
        assert_eq!(compressed.text_color, Some(to_colorref(0x0000FF).0));
        let readonly = decorate(&state, &item("a.unknownext", FileType::File, READONLY));
        assert_eq!(readonly.text_color, None, "既定の規則が残っている");
    }

    #[test]
    fn an_empty_rule_table_is_not_the_same_as_writing_nothing() {
        // `Some(&[])`（空の表を書いた）で既定が戻ってくるのは説明が付かない。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &attr_config_with(Vec::new()));
        let roles = decorate(&state, &item("a.unknownext", FileType::File, READONLY));
        assert_eq!(roles.text_color, None);
    }

    #[test]
    fn a_rule_without_a_color_uses_the_built_in_attribute_color() {
        let config = attr_config_with(vec![rule("encrypted", None, None)]);
        for dark in [false, true] {
            let state = FileColorState::new();
            state.refresh(&tokens(dark), &config);
            let roles = decorate(&state, &item("a.unknownext", FileType::File, ENCRYPTED));
            assert_eq!(roles.text_color, attr_color(dark));
        }
    }

    #[test]
    fn attribute_rules_apply_per_theme() {
        let config = attr_config_with(vec![rule("readonly", Some("#102030"), Some("#405060"))]);
        for (dark, expected) in [(false, 0x102030), (true, 0x405060)] {
            let state = FileColorState::new();
            state.refresh(&tokens(dark), &config);
            let roles = decorate(&state, &item("a.unknownext", FileType::File, READONLY));
            assert_eq!(roles.text_color, Some(to_colorref(expected).0));
        }
    }

    #[test]
    fn broken_attribute_rules_only_drop_their_own_row() {
        // 壊れた 1 行で機能ごと落とさない。読めない色は既定色へ倒して規則自体は生かし、
        // 属性名の無い行・未知の属性名の行だけを捨てる。
        let config = attr_config_with(vec![
            AttributeRuleConfig {
                attr: None,
                light: Some("#FFFFFF".into()),
                dark: None,
            },
            rule("nosuchattr", Some("#FFFFFF"), None),
            rule("system", Some("これは色ではない"), None),
            rule("readonly", Some("#123456"), None),
        ]);
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let system = decorate(&state, &item("a.unknownext", FileType::File, SYSTEM));
        assert_eq!(
            system.text_color,
            attr_color(false),
            "読めない色は既定へ倒す"
        );
        let readonly = decorate(&state, &item("a.unknownext", FileType::File, READONLY));
        assert_eq!(readonly.text_color, Some(to_colorref(0x123456).0));
    }

    #[test]
    fn all_rules_broken_means_no_attribute_color() {
        // 全部落ちたときに内蔵既定へ戻すと、利用者が置き換えた規則が黙って復活する。
        let config = attr_config_with(vec![rule("nosuchattr", Some("#FFFFFF"), None)]);
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let roles = decorate(
            &state,
            &item("a.unknownext", FileType::File, READONLY | SYSTEM),
        );
        assert_eq!(roles.text_color, None);
    }

    #[test]
    fn the_attribute_color_survives_disabled_coloring() {
        // 拡張子別の色分けを切っても属性色は残る（`dim_hidden` と同じ独立性）。
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                enabled: Some(false),
                attribute_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let roles = decorate(&state, &item("setup.exe", FileType::File, READONLY));
        assert_eq!(roles.text_color, attr_color(false));
    }

    #[test]
    fn high_contrast_drops_the_attribute_color_too() {
        let mut hc = tokens(false);
        hc.high_contrast = true;
        let state = FileColorState::new();
        state.refresh(&hc, &attr_config());
        let roles = decorate(&state, &item("a.unknownext", FileType::File, READONLY));
        assert_eq!(roles.text_color, None);
    }

    #[test]
    fn hidden_attribute_items_can_be_both_dimmed_and_colored() {
        // 淡色（行の状態）と属性色（名前の色）は別の軸なので同時に効く。
        let config = attr_config_with(vec![rule("hidden", None, None)]);
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let roles = decorate(&state, &item("a.txt", FileType::File, HIDDEN_BIT));
        assert_eq!(roles.text_color, attr_color(false));
        assert!(roles.dimmed, "隠し属性の淡色表示まで止まっている");
    }

    /// `config.toml.example` の `[[file_colors.attribute_rules]]` ブロックを読む。
    /// `(属性名, ライト色, ダーク色)` を書かれた順に返す。
    fn documented_attribute_rules() -> Vec<(String, u32, u32)> {
        let example = include_str!("../../../config.toml.example");
        let mut out = Vec::new();
        let mut current: Option<(Option<String>, Option<u32>, Option<u32>)> = None;
        let flush = |slot: &mut Option<(Option<String>, Option<u32>, Option<u32>)>,
                     out: &mut Vec<(String, u32, u32)>| {
            if let Some((Some(attr), Some(light), Some(dark))) = slot.take() {
                out.push((attr, light, dark));
            }
        };
        for line in example.lines() {
            let line = line.trim_end();
            if line == "# [[file_colors.attribute_rules]]" {
                flush(&mut current, &mut out);
                current = Some((None, None, None));
                continue;
            }
            let Some(slot) = current.as_mut() else {
                continue;
            };
            let Some(body) = line.strip_prefix("# ") else {
                flush(&mut current, &mut out);
                continue;
            };
            let Some((name, value)) = body.split_once('=') else {
                flush(&mut current, &mut out);
                continue;
            };
            let quoted = value.split('"').nth(1).unwrap_or_default();
            match name.trim() {
                "attr" => slot.0 = Some(quoted.to_string()),
                "light" => slot.1 = parse_hex_rgb(quoted),
                "dark" => slot.2 = parse_hex_rgb(quoted),
                _ => {}
            }
        }
        flush(&mut current, &mut out);
        assert!(
            !out.is_empty(),
            "example に [[file_colors.attribute_rules]] ブロックが無い"
        );
        out
    }

    #[test]
    fn config_example_documents_the_current_attribute_defaults() {
        // #865 / #1416 と同じ drift 検出。example の先頭 2 ブロックが内蔵既定そのもの。
        let documented = documented_attribute_rules();
        let expected: Vec<(String, u32, u32)> = DEFAULT_ATTRIBUTE_RULES
            .iter()
            .map(|kind| {
                (
                    kind.as_str().to_string(),
                    DEFAULT_ATTRIBUTE_COLOR.0,
                    DEFAULT_ATTRIBUTE_COLOR.1,
                )
            })
            .collect();
        assert_eq!(
            documented[..expected.len()],
            expected[..],
            "config.toml.example の [[file_colors.attribute_rules]] が内蔵既定と食い違う"
        );
    }

    /// `config.toml.example` が**例として配る**規則の色に要求する色相距離（度）。
    ///
    /// 内蔵既定に課す [`MIN_WARNING_HUE_DISTANCE`]（40°）より緩いのは、既定色と違って
    /// この色を採るかどうかは利用者が選ぶため。それでも門を置くのは、**例はそのまま
    /// 写される**から——`config_repository` の検査が example を全行 uncomment して読ませている
    /// とおり、ここが利用者の唯一の入口になる。
    ///
    /// 30° は「既にグループ色どうしが取っている最小距離」（`Audio` 181.1° と `Document` 213.1°
    /// の 32.0°）のすぐ下。これ以上緩めると**同一色**を配っても門を通る——実際、最初の例は
    /// 圧縮属性に `document` グループとビット単位で同じ色を書いており、コメントだけが
    /// 「色相が近い」と誤って主張していた（セルフレビュー medium）。
    const MIN_EXAMPLE_HUE_DISTANCE: f64 = 30.0;

    #[test]
    fn config_example_rule_colors_are_distinguishable() {
        // 既定の 2 規則は同じ 1 色なので、比較対象から属性色そのものは外す（自分との距離 0°）。
        for (dark, attribute) in [
            (false, DEFAULT_ATTRIBUTE_COLOR.0),
            (true, DEFAULT_ATTRIBUTE_COLOR.1),
        ] {
            let warning = if dark {
                SUSPICIOUS_COLOR.1
            } else {
                SUSPICIOUS_COLOR.0
            };
            let others: Vec<(String, u32)> = DEFAULT_COLORS
                .iter()
                .map(|(group, light_rgb, dark_rgb)| {
                    (
                        group.as_str().to_string(),
                        if dark { *dark_rgb } else { *light_rgb },
                    )
                })
                .chain([("偽装名の警告".to_string(), warning)])
                .collect();
            for (attr, light_rgb, dark_rgb) in documented_attribute_rules() {
                let rgb = if dark { dark_rgb } else { light_rgb };
                if rgb == attribute {
                    continue; // 既定の属性色をそのまま書いた規則（既定の 2 本）。
                }
                let Some(rule_hue) = hue_degrees(rgb) else {
                    continue;
                };
                for (label, fg) in &others {
                    let Some(other_hue) = hue_degrees(*fg) else {
                        continue;
                    };
                    let distance = hue_distance(rule_hue, other_hue);
                    assert!(
                        distance >= MIN_EXAMPLE_HUE_DISTANCE,
                        "example の attr = {attr:?} に書いた {} 用色 #{rgb:06X}（色相 {rule_hue:.0}°）は {label} の #{fg:06X}（{other_hue:.0}°）と {distance:.0}° しか離れていない",
                        if dark { "ダーク" } else { "ライト" },
                    );
                }
            }
        }
    }

    #[test]
    fn config_example_only_names_real_attributes() {
        // example に書いた綴りが実装で解釈できないと、そのまま写した利用者の規則が黙って落ちる。
        for (attr, _, _) in documented_attribute_rules() {
            assert!(
                FileAttrKind::parse(&attr).is_some(),
                "config.toml.example の attr = {attr:?} を解釈できない"
            );
        }
    }

    // --- 作成日時の経過時間の色分け（#1438） -------------------------------

    /// 作成日時だけを「今から `elapsed` 前」にした項目（更新日時は持たせない）。
    fn created_item(name: &str, elapsed: Duration) -> FileItem {
        let mut item = FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\dir\\{name}")),
            FileType::File,
            0,
            None,
            0,
        );
        item.created = Some(SystemTime::now() - elapsed);
        item
    }

    /// 作成日時の色分けだけを有効にした設定。
    fn created_age_config() -> AppConfig {
        AppConfig {
            file_colors: Some(FileColorConfig {
                created_age_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn created_age_colors_are_off_unless_asked_for() {
        assert!(!AppConfig::default().created_age_colors_enabled());
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let roles = decorate(&state, &created_item("a.txt", Duration::from_secs(60)));
        assert_eq!(roles.created_color, None);
    }

    #[test]
    fn each_band_paints_the_created_column() {
        for dark in [false, true] {
            let state = FileColorState::new();
            state.refresh(&tokens(dark), &created_age_config());
            let cases = [
                (AgeBand::Day, Duration::from_secs(60)),
                (AgeBand::Week, Duration::from_secs(3 * 24 * 60 * 60)),
                (AgeBand::Month, Duration::from_secs(10 * 24 * 60 * 60)),
                (AgeBand::Older, Duration::from_secs(365 * 24 * 60 * 60)),
            ];
            for (band, elapsed) in cases {
                let roles = decorate(&state, &created_item("a.txt", elapsed));
                assert_eq!(
                    roles.created_color,
                    age_color(band, dark),
                    "{:?} の色が作成日時列へ載らない",
                    band
                );
            }
        }
    }

    #[test]
    fn the_two_date_columns_switch_independently() {
        // 色表は共用するが門は別。片方だけ有効にしたときにもう片方の列が色付くと、
        // 「更新はまだ新しいのに作成も暖色」といった読み違いが起きる。
        let both = AppConfig {
            file_colors: Some(FileColorConfig {
                age_colors: Some(true),
                created_age_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut item = aged_item("a.txt", Duration::from_secs(60));
        item.created = Some(SystemTime::now() - Duration::from_secs(365 * 24 * 60 * 60));

        for (config, modified, created) in [
            (age_config(), age_color(AgeBand::Day, false), None),
            (created_age_config(), None, age_color(AgeBand::Older, false)),
            (
                both,
                age_color(AgeBand::Day, false),
                age_color(AgeBand::Older, false),
            ),
        ] {
            let state = FileColorState::new();
            state.refresh(&tokens(false), &config);
            let roles = decorate(&state, &item);
            assert_eq!(roles.modified_color, modified);
            assert_eq!(roles.created_color, created);
        }
    }

    #[test]
    fn the_two_date_columns_share_one_band_table() {
        // 帯の色は「新しい＝暖色」という 1 つの意味。列ごとに別の色表を持つと、同じ
        // 「24 時間以内」が列によって違う色になる。上書きも 1 か所で両方に効く。
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                age_colors: Some(true),
                created_age_colors: Some(true),
                age_light: Some(BTreeMap::from([("day".to_string(), "#010203".to_string())])),
                ..Default::default()
            }),
            ..Default::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let mut item = aged_item("a.txt", Duration::from_secs(60));
        item.created = Some(SystemTime::now() - Duration::from_secs(60));
        let roles = decorate(&state, &item);
        assert_eq!(roles.modified_color, Some(to_colorref(0x010203).0));
        assert_eq!(roles.created_color, roles.modified_color);
    }

    #[test]
    fn an_item_without_a_created_time_gets_no_color() {
        // 作成日時を供給しない FS（S3・SFTP/FTP・書庫・Dropbox。#1748）は列も `----`。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &created_age_config());
        let roles = decorate(&state, &aged_item("a.txt", Duration::from_secs(60)));
        assert_eq!(roles.created_color, None);
    }

    #[test]
    fn the_parent_entry_gets_no_created_color() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &created_age_config());
        let mut item = item("..", FileType::ParentDir, 0);
        item.created = Some(SystemTime::now());
        assert_eq!(decorate(&state, &item).created_color, None);
    }

    #[test]
    fn a_future_created_time_is_treated_as_the_newest_band() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &created_age_config());
        let mut item = item("a.txt", FileType::File, 0);
        item.created = Some(SystemTime::now() + Duration::from_secs(60 * 60));
        assert_eq!(
            decorate(&state, &item).created_color,
            age_color(AgeBand::Day, false)
        );
    }

    #[test]
    fn high_contrast_drops_the_created_age_colors_too() {
        let mut hc = tokens(false);
        hc.high_contrast = true;
        let state = FileColorState::new();
        state.refresh(&hc, &created_age_config());
        let roles = decorate(&state, &created_item("a.txt", Duration::from_secs(60)));
        assert_eq!(roles.created_color, None);
    }

    #[test]
    fn neither_date_color_lands_on_the_name() {
        // 経過時間の色は日時列だけ。名前列（拡張子色・警告色・属性色）へ漏れると、
        // どちらの軸の色か読めなくなる。#1416 の同名の検査は更新日時列だけを見ており、
        // 作成日時列を足したぶんをここで測る。
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                age_colors: Some(true),
                created_age_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let mut item = aged_item("notes.unknownext", Duration::from_secs(60));
        item.created = Some(SystemTime::now());
        let roles = decorate(&state, &item);
        assert!(roles.modified_color.is_some());
        assert!(roles.created_color.is_some());
        assert_eq!(roles.text_color, None);
    }
}
