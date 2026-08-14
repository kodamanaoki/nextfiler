//! アーカイブのファイル名エンコーディング（#1502）。
//!
//! ZIP のエントリ名は、汎用ビットフラグ 11（UTF-8 フラグ）が立っていなければ「どの文字
//! コードで書かれているか」がアーカイブ自身に入っていない。NextFiler は設定
//! `zip_filename_encoding`（初回起動時にシステムの ANSI コードページを保存）を既定として
//! 使うが、日本語 Windows で中国語圏の ZIP を開くような**書庫ごとに正解が違う**ケースは
//! 1 つのグローバル値では救えない。ここはその救済で、書庫 1 つ単位の上書きを預かる。
//!
//! # 閲覧側と展開側で同じ値を配る（#1283 の不変条件）
//!
//! ZIP のコードページは**閲覧（`archive://` として開いた一覧）と展開（展開コマンド）の
//! 双方**が使う。片方だけに配ると、同じ書庫で一覧に出る名前と展開されるファイル名が
//! 食い違う。#1283 はそれを「`main.rs` が 1 つの値を両方へ配る」形で守っていた。
//!
//! 書庫ごとの上書きが入ると「1 つの値」では表せなくなるため、**同じ解決器を両方へ配る**形へ
//! 一般化する。閲覧側 [`ZipArchiveProvider`] も展開側 [`LocalFileSystem`] も、呼び出しごとに
//! 対象アーカイブの物理パスを受け取っているので、そのパスでここを引けば両側の答えが必ず
//! 一致する（[`code_page_for`](ArchiveEncoding::code_page_for) が唯一の決定点）。
//!
//! [`ZipArchiveProvider`]: crate::infrastructure::zip_provider::ZipArchiveProvider
//! [`LocalFileSystem`]: crate::infrastructure::local_filesystem::LocalFileSystem
//!
//! # 形式ごとの既定（#1633）
//!
//! 対象は ZIP だけではない。LZH はヘッダーに UTF-8 フラグに相当するものすら持たないので、
//! 同じ救済が要る。ただし**既定は設定値ではない**——実在する LZH はほぼ日本語圏の道具で
//! 作られており、閲覧者の ACP が 1252 でも CP932 が当たる。そこで形式側が
//! [`ArchiveProvider::filename_code_page_default`] で自分の既定を申告し、
//! [`code_page_for_format`](ArchiveEncoding::code_page_for_format) が
//! **上書き → 形式の既定 → 設定**の順に落とす。ここを 1 か所にしてあるので、復号に使う値と
//! ポップアップの「既定」表示が割れない。
//!
//! [`ArchiveProvider::filename_code_page_default`]:
//!     crate::domain::archive_provider::ArchiveProvider::filename_code_page_default
//!
//! # 物理アーカイブ単位
//!
//! 上書きの単位は**物理ファイルとして存在するアーカイブ**である。書庫内書庫（ネスト）は
//! 内側を一時ファイルへ書き出してから開くため、provider が受け取る物理パスは実行のたびに
//! 変わる一時パスで、利用者が指せるパスと構造的に対応しない。ネストは対象外
//! （UI 側が対象解決の時点で落とす）。
//!
//! # セッション限り
//!
//! 上書きは設定ファイルへ書かない。「この書庫は化けているから読み替える」という一時的な
//! 救済で、次回起動時まで覚えていてほしい種類の設定ではないため。恒久的に変えたいときは
//! 既定そのもの（`zip_filename_encoding`）を直す。

use std::path::Path;
use std::sync::RwLock;

/// 手動指定のポップアップ（#1502）に並べる候補 1 件。
pub struct CodePageChoice {
    /// Windows コードページ番号。設定 `zip_filename_encoding` に書く値と同じ。
    pub code_page: u32,
    /// 表示名。文字コード名は固有名詞なので i18n しない（#1361 と同じ扱い）。番号を併記する
    /// のは、設定ファイルへ恒久的に書き写すときにそのまま使えるようにするため。
    pub label: &'static str,
}

/// ポップアップに並べる候補の正典（#1502）。
///
/// **ZIP のエントリ名として現実に使われるコードページ**を挙げる。
/// [`TextEncoding::MENU_CANDIDATES`](crate::application::preview::TextEncoding::MENU_CANDIDATES)
/// は流用しない——あちらはテキスト**内容**の候補で、UTF-16 や ISO-2022-JP のように ZIP の
/// 名前としては現れないものを含み、逆に DOS 時代の書庫が使う CP437 / CP850 を持たない。
/// 「同じ型の全部と見せる分は別の定数にする」（#1361）の一段外側で、**語彙そのものが別**。
///
/// 並びは Unicode → 日本語 → 他の CJK → DOS → Windows の各国語。
pub const MENU_CANDIDATES: &[CodePageChoice] = &[
    CodePageChoice {
        code_page: 65001,
        label: "UTF-8 (65001)",
    },
    CodePageChoice {
        code_page: 932,
        label: "Shift_JIS (932)",
    },
    CodePageChoice {
        code_page: 936,
        label: "GBK (936)",
    },
    CodePageChoice {
        code_page: 949,
        label: "UHC (949)",
    },
    CodePageChoice {
        code_page: 950,
        label: "Big5 (950)",
    },
    CodePageChoice {
        code_page: 437,
        label: "OEM US (437)",
    },
    CodePageChoice {
        code_page: 850,
        label: "OEM Latin-1 (850)",
    },
    CodePageChoice {
        code_page: 1250,
        label: "Windows-1250 (1250)",
    },
    CodePageChoice {
        code_page: 1251,
        label: "Windows-1251 (1251)",
    },
    CodePageChoice {
        code_page: 1252,
        label: "Windows-1252 (1252)",
    },
    CodePageChoice {
        code_page: 874,
        label: "Windows-874 (874)",
    },
];

/// アーカイブのファイル名エンコーディングの決定点（#1502）。
///
/// 既定 1 つと、物理アーカイブごとの上書きを持つ。アプリ全体で**ただ 1 つ**を作り、閲覧側と
/// 展開側の両方へ同じ `Arc` を配る（モジュールの説明を参照）。
pub struct ArchiveEncoding {
    /// 上書きが無いときのコードページ。設定 `zip_filename_encoding`（未確定なら UTF-8）。
    default_code_page: u32,
    /// 物理アーカイブパスの UTF-16 列（無変換）とコードページの対。
    ///
    /// **`HashMap` にしない。** 「同じ書庫か」は Windows の序数・大文字小文字非区別の比較器
    /// （[`same_archive`]）で決まり、それと整合するハッシュを作る手段が無いため、線形に突き
    /// 合わせる。件数は**利用者がこのセッションで指定した書庫の数**（通常 0〜数件）で、
    /// 指定が 1 件も無ければ比較そのものが走らない。
    overrides: RwLock<Vec<(Vec<u16>, u32)>>,
}

/// 2 つのパスが同じ書庫を指すか。**「同じ書庫か」の唯一の規則**（#1502）。
///
/// 上書きの引き当て（[`ArchiveEncoding::override_for`]）と、指定後にどのタブを掃き出すかの
/// 判定は、**必ずこの 1 つを通す**。片方だけ別の畳み方を書くと「上書きは効いたのに掃き出しは
/// 走らない」（あるいはその逆）という形でずれる。
///
/// 判定そのものは [`path_identity::same_path`] へ委ねる。理由はそちらの doc にまとめてある
/// （序数比較でなければならないこと・`String` を経由しないこと・I/O を持ち込まないこと）。
///
/// [`path_identity::same_path`]: crate::infrastructure::path_identity::same_path
pub fn same_archive(left: &Path, right: &Path) -> bool {
    crate::infrastructure::path_identity::same_path(left, right)
}

impl ArchiveEncoding {
    /// 既定のコードページを指定して作る。
    pub fn new(default_code_page: u32) -> Self {
        Self {
            default_code_page,
            overrides: RwLock::new(Vec::new()),
        }
    }

    /// 上書きが無いときに使うコードページ（設定 `zip_filename_encoding`）。
    pub fn default_code_page(&self) -> u32 {
        self.default_code_page
    }

    /// `archive_path` のエントリ名を復号するコードページ。**閲覧側と展開側の唯一の決定点**。
    ///
    /// 形式ごとの既定を持たない形式（ZIP）用の入口。持つ形式は
    /// [`code_page_for_format`](Self::code_page_for_format) を使う。
    pub fn code_page_for(&self, archive_path: &Path) -> u32 {
        self.code_page_for_format(archive_path, None)
    }

    /// 形式の既定（[`ArchiveProvider::filename_code_page_default`]）を踏まえた決定点（#1633）。
    ///
    /// 優先順は **書庫ごとの上書き → 形式の既定 → 設定 `zip_filename_encoding`**。
    /// 形式の既定を設定より優先するのは、それが「閲覧者の環境ではなく書庫の出自で決まる」と
    /// 申告された値だからである（LZH の CP932）。利用者が明示的に選んだ上書きだけがそれを覆す。
    ///
    /// [`ArchiveProvider::filename_code_page_default`]:
    ///     crate::domain::archive_provider::ArchiveProvider::filename_code_page_default
    pub fn code_page_for_format(&self, archive_path: &Path, format_default: Option<u32>) -> u32 {
        self.override_for(archive_path)
            .unwrap_or_else(|| self.effective_default(format_default))
    }

    /// 上書きが無いときに使う値。指定ポップアップの「既定」表示もここを引く（#1633）。
    pub fn effective_default(&self, format_default: Option<u32>) -> u32 {
        format_default.unwrap_or(self.default_code_page)
    }

    /// `archive_path` に手動指定があればその値（無ければ `None`）。
    ///
    /// [`code_page_for`](Self::code_page_for) と違い**既定へ落とさない**。ポップアップの
    /// チェック位置は「指定されているか」で決まり、たまたま既定と同じ値を選んだ状態と
    /// 何も指定していない状態を区別する必要がある。
    pub fn override_for(&self, archive_path: &Path) -> Option<u32> {
        use crate::infrastructure::path_identity;

        let entries = self.overrides.read().ok()?;
        if entries.is_empty() {
            // 指定が 1 件も無いのが通常の状態。比較器を呼ばずに抜ける。
            return None;
        }
        let wide = path_identity::wide(archive_path);
        entries
            .iter()
            .find(|(stored, _)| path_identity::same_wide(stored, &wide))
            .map(|(_, code_page)| *code_page)
    }

    /// `archive_path` の手動指定を設定する（`None` で解除＝既定へ戻す）。
    pub fn set_override(&self, archive_path: &Path, code_page: Option<u32>) {
        use crate::infrastructure::path_identity;

        let wide = path_identity::wide(archive_path);
        let Ok(mut entries) = self.overrides.write() else {
            return;
        };
        // 既存の綴りが残っていると、次の引き当てでどちらが当たるか分からなくなる。
        // 設定でも解除でも、まず同じ書庫を指す項目を全部落としてから入れ直す。
        entries.retain(|(stored, _)| !path_identity::same_wide(stored, &wide));
        if let Some(code_page) = code_page {
            entries.push((wide, code_page));
        }
    }
}

impl Default for ArchiveEncoding {
    /// 設定なしで構築されるテスト・後方互換用フォールバック。ZIP のエントリ名を UTF-8 として
    /// 扱う（閲覧側 `ZipArchiveProvider::default` / 展開側 `LocalFileSystem::new` と同じ既定）。
    fn default() -> Self {
        Self::new(crate::infrastructure::code_page::CP_UTF8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn code_page_falls_back_to_the_default_without_an_override() {
        let encoding = ArchiveEncoding::new(932);
        assert_eq!(encoding.code_page_for(Path::new(r"C:\a.zip")), 932);
        assert_eq!(encoding.override_for(Path::new(r"C:\a.zip")), None);
    }

    #[test]
    fn override_applies_only_to_the_archive_it_was_set_on() {
        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(Path::new(r"C:\cn.zip"), Some(936));

        assert_eq!(encoding.code_page_for(Path::new(r"C:\cn.zip")), 936);
        assert_eq!(
            encoding.code_page_for(Path::new(r"C:\jp.zip")),
            932,
            "上書きは書庫 1 つ単位。ほかの書庫は既定のまま"
        );
    }

    /// 解除は「既定と同じ値を入れる」ではなく**表から消す**（`override_for` が `None` に戻る）。
    /// 既定と同じ値を残すと、ポップアップのチェックが「自動」ではなくその候補に付いたままになる。
    #[test]
    fn clearing_an_override_removes_the_entry() {
        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(Path::new(r"C:\a.zip"), Some(936));
        encoding.set_override(Path::new(r"C:\a.zip"), None);

        assert_eq!(encoding.override_for(Path::new(r"C:\a.zip")), None);
        assert_eq!(encoding.code_page_for(Path::new(r"C:\a.zip")), 932);
    }

    /// **別の綴りで指定し直しても、指す先は 1 つに保たれる。**
    ///
    /// 表は線形に突き合わせるので、同じ書庫を指す項目が 2 つ残ると「どちらが当たるか」が
    /// 並び順まかせになる。設定は必ず既存項目を落としてから入れ直すこと（`set_override` の
    /// `retain`）を、大文字小文字違いの綴りで押さえる。
    #[test]
    fn setting_an_override_again_with_different_casing_replaces_it() {
        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(&PathBuf::from(r"C:\Temp\A.zip"), Some(936));
        encoding.set_override(&PathBuf::from(r"c:\temp\a.zip"), Some(949));

        assert_eq!(
            encoding.override_for(Path::new(r"C:\Temp\A.zip")),
            Some(949)
        );
        assert_eq!(
            encoding.override_for(Path::new(r"c:\temp\a.zip")),
            Some(949)
        );

        // 解除も綴り違いで効く（片方の綴りの項目だけが残らない）。
        encoding.set_override(&PathBuf::from(r"C:\TEMP\A.ZIP"), None);
        assert_eq!(encoding.override_for(Path::new(r"C:\Temp\A.zip")), None);
    }

    /// **形式が既定を申告したら、設定 `zip_filename_encoding` より優先する**（#1633）。
    ///
    /// LZH は閲覧者の ACP ではなく CP932 が既定。設定値を優先すると、非日本語環境では
    /// 従来（Shift_JIS 決め打ち）読めていた書庫が既定で化ける。
    #[test]
    fn a_format_default_wins_over_the_setting() {
        let encoding = ArchiveEncoding::new(1252);

        assert_eq!(
            encoding.code_page_for_format(Path::new(r"C:\a.lzh"), Some(932)),
            932
        );
        assert_eq!(encoding.effective_default(Some(932)), 932);

        // 申告しない形式（ZIP）は設定値のまま。`code_page_for` は申告なしと同じ答えを返す。
        assert_eq!(
            encoding.code_page_for_format(Path::new(r"C:\a.zip"), None),
            1252
        );
        assert_eq!(
            encoding.effective_default(None),
            encoding.default_code_page()
        );
        assert_eq!(
            encoding.code_page_for(Path::new(r"C:\a.zip")),
            encoding.code_page_for_format(Path::new(r"C:\a.zip"), None)
        );
    }

    /// **利用者が選んだ上書きは形式の既定も覆す**（#1633）。覆せないと、CP932 以外で作られた
    /// LZH を読み替える手段が無くなる。
    #[test]
    fn an_override_wins_over_the_format_default() {
        let encoding = ArchiveEncoding::new(1252);
        encoding.set_override(Path::new(r"C:\cn.lzh"), Some(936));

        assert_eq!(
            encoding.code_page_for_format(Path::new(r"C:\cn.lzh"), Some(932)),
            936
        );
        assert_eq!(
            encoding.code_page_for_format(Path::new(r"C:\jp.lzh"), Some(932)),
            932,
            "ほかの書庫は形式の既定のまま"
        );
    }

    /// 既定と同じ値を**明示的に選んだ**状態は、指定なしと区別して覚える。
    #[test]
    fn an_override_equal_to_the_default_is_still_an_override() {
        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(Path::new(r"C:\a.zip"), Some(932));

        assert_eq!(encoding.override_for(Path::new(r"C:\a.zip")), Some(932));
    }

    /// Windows のパスは大文字小文字を区別しない。UI が指したパスと provider が受け取るパスで
    /// 綴りが揺れても同じ書庫として引けること。
    ///
    /// **非 ASCII も畳む。** アドレスバーへ `C:\ärchiv\a.zip` と手入力して開き、そこで指定した
    /// 上書きは、親フォルダーの一覧から実体表記 `C:\Ärchiv\a.zip` で展開したときにも効かないと
    /// いけない——効かないと閲覧だけ新しいコードページで、展開は既定に戻る（PR#1631 再レビュー）。
    #[test]
    fn lookup_ignores_path_case() {
        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(&PathBuf::from(r"C:\Temp\Sample.ZIP"), Some(936));
        assert_eq!(
            encoding.code_page_for(Path::new(r"c:\temp\sample.zip")),
            936
        );

        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(&PathBuf::from(r"C:\ärchiv\a.zip"), Some(936));
        assert_eq!(
            encoding.code_page_for(Path::new(r"C:\Ärchiv\a.zip")),
            936,
            "手入力の表記で指定した上書きが、実体表記の展開に届いていない"
        );
        assert!(same_archive(
            Path::new(r"C:\ärchiv\a.zip"),
            Path::new(r"C:\Ärchiv\a.zip")
        ));
    }

    /// 未対サロゲートを含むパスで作った書庫パス。`lead` を変えると、`String` を経由する
    /// 実装では**同じ `U+FFFD` へ潰れて区別できなくなる**別々のパスになる（#1563 の
    /// `lone_surrogate_name_with` と同じ材料）。
    fn lone_surrogate_archive(lead: u16) -> PathBuf {
        use std::os::windows::ffi::OsStringExt;

        let mut wide: Vec<u16> = r"C:\work\".encode_utf16().collect();
        wide.push(lead);
        wide.extend(".zip".encode_utf16());
        PathBuf::from(std::ffi::OsString::from_wide(&wide))
    }

    /// **未対サロゲートだけが違う 2 つの書庫は別物として扱う**（#1563 の契約 × #1502）。
    ///
    /// Windows のファイル名は妥当な UTF-16 である必要がなく、一覧はそういう名前を `PathBuf` の
    /// まま返す。引き当てキーを `to_string_lossy()` で作ると両方 `U+FFFD` へ潰れて同じ書庫に
    /// 見えるため、片方に指定したコードページが**もう片方の閲覧と展開にも適用される**
    /// （PR #1631 レビュー P2）。掃き出しの対象判定まで巻き添えになるので、両方を押さえる。
    #[test]
    fn archives_differing_only_in_a_lone_surrogate_are_distinct() {
        let a = lone_surrogate_archive(0xD800);
        let b = lone_surrogate_archive(0xD801);
        assert_eq!(
            a.to_string_lossy(),
            b.to_string_lossy(),
            "前提: lossy 変換では区別できない 2 つのパス"
        );

        assert!(!same_archive(&a, &b), "別の書庫が同一と判定されている");

        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(&a, Some(936));
        assert_eq!(encoding.code_page_for(&a), 936);
        assert_eq!(
            encoding.code_page_for(&b),
            932,
            "指定していない書庫へ上書きが漏れている"
        );
        assert_eq!(encoding.override_for(&b), None);
    }

    /// 「同じ書庫か」を問う [`same_archive`] は、上書き表の引き当てと**同じ答え**を返す。
    ///
    /// 指定後にどのタブを掃き出すかはこの述語で決まるので、引き当てとずれると
    /// 「上書きは効いたのに一覧は古い名前のまま」になる。材料に未対サロゲートを使うのは、
    /// どちらか片方だけを lossy な実装へ書き直したときに**実際に割れる**組み合わせだから。
    #[test]
    fn same_archive_agrees_with_the_override_lookup() {
        let stored = lone_surrogate_archive(0xD800);
        let other = lone_surrogate_archive(0xD801);

        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(&stored, Some(936));

        // 同じ綴りは両方が真、違う綴りは両方が偽——2 つの判断が常に一致する。
        assert!(same_archive(&stored, &stored));
        assert_eq!(encoding.code_page_for(&stored), 936);
        assert!(!same_archive(&stored, &other));
        assert_eq!(encoding.code_page_for(&other), 932);
    }

    /// 候補が空だと「指定できるのに何も選べない」ポップアップになる。並びと表示名の重複も
    /// 一緒に見張る（同じ番号を 2 つ並べるとチェックが 2 か所に付く）。
    #[test]
    fn menu_candidates_are_unique_and_non_empty() {
        assert!(!MENU_CANDIDATES.is_empty());

        let mut code_pages: Vec<u32> = MENU_CANDIDATES.iter().map(|c| c.code_page).collect();
        let count = code_pages.len();
        code_pages.sort_unstable();
        code_pages.dedup();
        assert_eq!(code_pages.len(), count, "候補のコードページが重複している");

        let mut labels: Vec<&str> = MENU_CANDIDATES.iter().map(|c| c.label).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), count, "候補の表示名が重複している");
    }
}
