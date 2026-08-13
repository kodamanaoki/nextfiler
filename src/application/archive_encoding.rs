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
    /// 物理アーカイブパス（[`key`] で正規化）→ コードページ。
    overrides: RwLock<HashMap<String, u32>>,
}

/// 上書き表の引き当てキー。**「同じ書庫か」の唯一の規則**（#1502）。
///
/// Windows のパスは大文字小文字を区別しないので小文字へ畳む。UI（利用者が指した
/// `VirtualPath::Physical`）と provider / 展開が受け取る物理パスは同じ出所なので、これ以上の
/// 正規化（`canonicalize` など）は行わない——到達不能なパスで数十秒ブロックしうる
/// （#1192 の `Path::exists()` と同じ理由）うえ、引き当てが失敗しても「既定で開く」という
/// 元の挙動に戻るだけで壊れない。
///
/// 同一性を問う側（指定後にどのタブを掃き出すか）は [`same_archive`] を通すこと。畳み方を
/// 書き写すと、**上書きは効いたのに掃き出しは走らない**（あるいはその逆）という形でずれる。
fn key(archive_path: &Path) -> String {
    archive_path.to_string_lossy().to_lowercase()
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
    #[test]
    fn lookup_ignores_path_case() {
        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(&PathBuf::from(r"C:\Temp\Sample.ZIP"), Some(936));

        assert_eq!(
            encoding.code_page_for(Path::new(r"c:\temp\sample.zip")),
            936
        );
    }

    /// 「同じ書庫か」を問う [`same_archive`] は、上書き表の引き当てと**同じ答え**を返す。
    ///
    /// 指定後にどのタブを掃き出すかはこの述語で決まるので、引き当てとずれると
    /// 「上書きは効いたのに一覧は古い名前のまま」になる。材料に非 ASCII の大文字小文字を
    /// 使うのは、ASCII 限定の畳み方（`eq_ignore_ascii_case`）で書き直したときに**実際に
    /// 割れる**組み合わせだから——同じ規則を共有していることを、割れる材料で示す。
    #[test]
    fn same_archive_agrees_with_the_override_lookup() {
        let stored = PathBuf::from(r"C:\Ärchiv\SAMPLE.zip");
        let looked_up = PathBuf::from(r"c:\ärchiv\sample.zip");

        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(&stored, Some(936));

        assert!(
            same_archive(&stored, &looked_up),
            "同じ書庫と判定されるべき綴り"
        );
        assert_eq!(
            encoding.code_page_for(&looked_up),
            936,
            "同じ書庫と判定した綴りで上書きが引けていない"
        );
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
