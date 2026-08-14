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

use std::collections::HashMap;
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
    /// 物理アーカイブパス（[`key`] で正規化した UTF-16 列）→ コードページ。
    overrides: RwLock<HashMap<Vec<u16>, u32>>,
}

/// 上書き表の引き当てキー。**「同じ書庫か」の唯一の規則**（#1502）。
///
/// # `to_string_lossy` を通さない（#1563 の契約）
///
/// Windows のファイル名は UTF-16 コードユニット列であって、**妥当な UTF-16 である必要が無い**。
/// `to_string_lossy()` は未対サロゲートをすべて `U+FFFD` へ潰すため、そのコードユニットだけが
/// 違う 2 つの書庫が**同じキーになる**。片方へ上書きを設定すると、もう片方の閲覧と展開まで
/// その値で動き、[`same_archive`] 経由の掃き出しも別の書庫を巻き込む——「書庫 1 つ単位」という
/// 分離そのものが破れる。`src/infrastructure/local_filesystem/tests.rs` の #1563 契約が
/// 「未対サロゲートを `PathBuf` のまま保持する」ことを固定しており、そういうパスは現に一覧から
/// 流れてくる。よって鍵は UTF-16 のまま持つ。
///
/// # 大文字小文字は Windows の規則で畳む
///
/// 同じ書庫へ届く表記は、経路によって綴りが揺れる。アドレスバーへ手入力したパスは
/// `from_physical_entering_archives` が**入力表記のまま** `VirtualPath::Archive` に載せる一方、
/// 親フォルダーの一覧から選んで展開すると `FindFirstFileW` が返す**実体の表記**が渡る。ASCII
/// だけを自前で畳むと、この 2 つが非 ASCII の大文字小文字で食い違ったときに別のキーになり、
/// **閲覧だけ上書きが効いて展開は既定へ落ちる**（＝ #1283 が禁じている「一覧の名前と展開される
/// ファイル名の食い違い」が復活する。PR#1631 再レビュー）。
///
/// 畳み込みは [`path_identity::case_folded_key`] へ委ねる。ファイルシステムへは触らないので、
/// 8.3 短縮名やジャンクション越しの別名までは畳めない——そこまで寄せるには `GetLongPathNameW` /
/// `canonicalize` が要り、**到達不能なパス 1 件で数十秒ブロックする**（#1192 / #1198）。
/// この関数は書庫を列挙するたびに引かれるため、I/O は持ち込まない。
///
/// [`path_identity::case_folded_key`]: crate::infrastructure::path_identity::case_folded_key
///
/// 同一性を問う側（指定後にどのタブを掃き出すか）は [`same_archive`] を通すこと。畳み方を
/// 書き写すと、**上書きは効いたのに掃き出しは走らない**（あるいはその逆）という形でずれる。
fn key(archive_path: &Path) -> Vec<u16> {
    crate::infrastructure::path_identity::case_folded_key(archive_path)
}

/// 2 つのパスが同じ書庫を指すか。上書き表の引き当てと**同じ規則**で判定する（#1502）。
pub fn same_archive(left: &Path, right: &Path) -> bool {
    key(left) == key(right)
}

impl ArchiveEncoding {
    /// 既定のコードページを指定して作る。
    pub fn new(default_code_page: u32) -> Self {
        Self {
            default_code_page,
            overrides: RwLock::new(HashMap::new()),
        }
    }

    /// 上書きが無いときに使うコードページ（設定 `zip_filename_encoding`）。
    pub fn default_code_page(&self) -> u32 {
        self.default_code_page
    }

    /// `archive_path` のエントリ名を復号するコードページ。**閲覧側と展開側の唯一の決定点**。
    pub fn code_page_for(&self, archive_path: &Path) -> u32 {
        self.override_for(archive_path)
            .unwrap_or(self.default_code_page)
    }

    /// `archive_path` に手動指定があればその値（無ければ `None`）。
    ///
    /// [`code_page_for`](Self::code_page_for) と違い**既定へ落とさない**。ポップアップの
    /// チェック位置は「指定されているか」で決まり、たまたま既定と同じ値を選んだ状態と
    /// 何も指定していない状態を区別する必要がある。
    pub fn override_for(&self, archive_path: &Path) -> Option<u32> {
        let key = key(archive_path);
        self.overrides
            .read()
            .ok()
            .and_then(|map| map.get(&key).copied())
    }

    /// `archive_path` の手動指定を設定する（`None` で解除＝既定へ戻す）。
    pub fn set_override(&self, archive_path: &Path, code_page: Option<u32>) {
        let key = key(archive_path);
        let Ok(mut map) = self.overrides.write() else {
            return;
        };
        match code_page {
            Some(code_page) => {
                map.insert(key, code_page);
            }
            None => {
                map.remove(&key);
            }
        }
    }
}

impl Default for ArchiveEncoding {
    /// 設定なしで構築されるテスト・後方互換用フォールバック。ZIP のエントリ名を UTF-8 として
    /// 扱う（閲覧側 `ZipArchiveProvider::default` / 展開側 `LocalFileSystem::new` と同じ既定）。
    fn default() -> Self {
        Self::new(crate::infrastructure::zip_utils::CP_UTF8)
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
