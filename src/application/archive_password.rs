//! 暗号化書庫のパスワード（#1397）。
//!
//! パスワード付きの ZIP / 7z を展開・閲覧するには、書庫ごとに違う鍵を持ち回る必要がある。
//! ここはその預かり所で、構造は [`ArchiveEncoding`] とまったく同じ——**書庫 1 つ単位**の値を
//! 1 つの解決器が持ち、それを閲覧側（provider）と展開側（`LocalFileSystem`）へ**同じ `Arc` で
//! 配る**（#1502 の「1 つの解決器を配る」）。展開のために 1 度入れた鍵で、そのまま一覧も
//! プレビューも読めるのはこの形のため。片側だけに配ると「展開はできるのに中身が見えない」
//! （あるいはその逆）が生まれる。
//!
//! [`ArchiveEncoding`]: crate::application::archive_encoding::ArchiveEncoding
//!
//! # 尋ねるのは利用者が始めた経路だけ
//!
//! ここは**預かるだけで尋ねない**。プロンプトを出すのは
//! [`ArchivePasswordSource`](crate::domain::file_system::ArchivePasswordSource) を渡された
//! 経路——展開コマンドと、`archive://` を開こうとして「鍵が要る」で失敗したナビゲーション
//! ——の 2 つだけである。provider は預かっている鍵を黙って使うだけで、無ければ従来どおり
//! 失敗する。
//!
//! provider 自身に尋ねさせると、サムネイル生成・内容検索・ネストした書庫への進入といった
//! **利用者が始めていない走査**からモーダルが飛び出す。どれもワーカースレッドから
//! `read_entry` を引くので、「今どのフォルダーを見ているか」とは無関係に、何件でも、
//! 予告なく出うる。尋ねる経路を数え上げられる形にしておくのがこの分担の目的である。
//!
//! # 値をどこにも書き出さない
//!
//! - **設定ファイルへ書かない。** セッション限り（[`ArchiveEncoding`] の上書きと同じ扱い）。
//!   恒久的に覚える仕組みは資格情報ストア（DPAPI）の領分で、書庫 1 つのための一時的な鍵とは
//!   要求が違う。
//! - **ログへ出さない。** この型は [`std::fmt::Debug`] を実装しない。導出すると
//!   `{:?}` 1 つで平文が混ざり、`log::debug!` の 1 行で流出する。
//! - **照合キーに使わない。** 表を引くキーは書庫のパス（UTF-16 のまま）で、パスワードは
//!   値の側にしか現れない。

use std::path::Path;
use std::sync::RwLock;

/// 書庫ごとのパスワードの預かり所（#1397）。アプリ全体で **ただ 1 つ**作る。
///
/// [`Debug`](std::fmt::Debug) は**意図的に実装しない**（モジュールの説明を参照）。
#[derive(Default)]
pub struct ArchivePassword {
    /// 物理アーカイブパスの UTF-16 列（無変換）とパスワードの対。
    ///
    /// **`HashMap` にしない。** 「同じ書庫か」は Windows の序数・大文字小文字非区別の比較器
    /// （[`path_identity::same_wide`]）で決まり、それと整合するハッシュを作る手段が無いため、
    /// 線形に突き合わせる。件数は**利用者がこのセッションで鍵を入れた書庫の数**（通常 0〜数件）
    /// で、1 件も無ければ比較そのものが走らない。
    ///
    /// [`path_identity::same_wide`]: crate::infrastructure::path_identity::same_wide
    entries: RwLock<Vec<(Vec<u16>, String)>>,
}

impl ArchivePassword {
    /// 空の預かり所を作る。
    pub fn new() -> Self {
        Self::default()
    }

    /// `archive_path` に預かっている鍵（無ければ `None`）。
    ///
    /// **尋ねない。** 呼び出し側が provider（黙って使う）か、プロンプトを持つ経路かに関わらず、
    /// ここは覚えている値を返すだけである。
    pub fn password_for(&self, archive_path: &Path) -> Option<String> {
        use crate::infrastructure::path_identity;

        let entries = self.entries.read().ok()?;
        if entries.is_empty() {
            // 鍵を 1 つも預かっていないのが通常の状態。比較器を呼ばずに抜ける。
            return None;
        }
        let wide = path_identity::wide(archive_path);
        entries
            .iter()
            .find(|(stored, _)| path_identity::same_wide(stored, &wide))
            .map(|(_, password)| password.clone())
    }

    /// `archive_path` の鍵を預ける（`None` で忘れる）。
    ///
    /// 預けるのは**実際に通ったことが分かった鍵だけ**にする（`ArchivePasswordSource` の
    /// `accept`）。入力された時点で預けると、打ち間違いがそのまま次の一覧・プレビューへ
    /// 引き継がれ、「1 度間違えるとその書庫は開けないまま」になる。
    pub fn set(&self, archive_path: &Path, password: Option<String>) {
        use crate::infrastructure::path_identity;

        let wide = path_identity::wide(archive_path);
        let Ok(mut entries) = self.entries.write() else {
            return;
        };
        // 既存の綴りが残っていると、次の引き当てでどちらが当たるか分からなくなる。
        // 預けるときも忘れるときも、まず同じ書庫を指す項目を全部落としてから入れ直す。
        entries.retain(|(stored, _)| !path_identity::same_wide(stored, &wide));
        if let Some(password) = password {
            entries.push((wide, password));
        }
    }

    /// 鍵を 1 つも預かっていないか。**テストが「どこにも残っていない」を確かめるための入口**で、
    /// 本番の判断には使わない（本番は必ず書庫を指定して [`password_for`](Self::password_for) を引く）。
    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.entries.read().map(|e| e.is_empty()).unwrap_or(true)
    }
}

/// 展開ジョブが使う調達先（#1397）。**預かり所と尋ね先を束ねる唯一の場所**。
///
/// 展開側（infrastructure）は「鍵をどこから得ているか」を知らないので、覚えている値を返すのか
/// 利用者へ尋ねるのかの判断はここにしかない。判断は 2 行に尽きる:
///
/// - `retry` が偽なら**まず預かっている鍵**。ここで尋ねてしまうと、覚えているのに毎回訊く。
/// - `retry` が真なら**預かりを捨ててから尋ねる**。捨てないと、拒否された鍵がそのまま次の
///   一覧・プレビューでも使われ続け、その書庫は開けないままになる。
pub struct JobArchivePassword<'a> {
    store: &'a ArchivePassword,
    ui: &'a dyn crate::domain::job_ui::JobUiDelegate,
}

impl<'a> JobArchivePassword<'a> {
    pub fn new(
        store: &'a ArchivePassword,
        ui: &'a dyn crate::domain::job_ui::JobUiDelegate,
    ) -> Self {
        Self { store, ui }
    }
}

impl crate::domain::file_system::ArchivePasswordSource for JobArchivePassword<'_> {
    fn password(&self, archive_path: &Path, retry: bool) -> Option<String> {
        if !retry && let Some(stored) = self.store.password_for(archive_path) {
            return Some(stored);
        }
        if retry {
            self.store.set(archive_path, None);
        }
        // 尋ねるときに渡すのは**ファイル名だけ**。ダイアログはどの書庫かを示せればよく、
        // フルパスを出すと長いパスでレイアウトが崩れる。
        let name = archive_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.ui.ask_archive_password(&name, retry)
    }

    fn accept(&self, archive_path: &Path, password: &str) {
        self.store.set(archive_path, Some(password.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::ArchivePasswordSource;
    use crate::domain::job_ui::{ConflictInfo, JobUiDelegate, OverwriteChoice};
    use std::path::PathBuf;
    use std::sync::Mutex;

    #[test]
    fn nothing_is_remembered_until_something_is_stored() {
        let store = ArchivePassword::new();
        assert!(store.is_empty());
        assert_eq!(store.password_for(Path::new(r"C:\a.zip")), None);
    }

    /// 鍵は**書庫 1 つ単位**。ほかの書庫へ漏れない。
    #[test]
    fn a_password_applies_only_to_the_archive_it_was_stored_on() {
        let store = ArchivePassword::new();
        store.set(Path::new(r"C:\secret.zip"), Some("hunter2".to_string()));

        assert_eq!(
            store.password_for(Path::new(r"C:\secret.zip")),
            Some("hunter2".to_string())
        );
        assert_eq!(store.password_for(Path::new(r"C:\other.zip")), None);
    }

    /// 忘れるのは「空文字を入れる」ではなく**表から消す**。空文字を残すと、鍵なしで開ける
    /// 書庫と「鍵は預かっているが空」の区別が付かなくなる。
    #[test]
    fn forgetting_removes_the_entry() {
        let store = ArchivePassword::new();
        store.set(Path::new(r"C:\a.zip"), Some("pw".to_string()));
        store.set(Path::new(r"C:\a.zip"), None);

        assert_eq!(store.password_for(Path::new(r"C:\a.zip")), None);
        assert!(store.is_empty());
    }

    /// **別の綴りで入れ直しても、指す先は 1 つに保たれる。** 表は線形に突き合わせるので、
    /// 同じ書庫を指す項目が 2 つ残ると「どちらが当たるか」が並び順まかせになる。
    #[test]
    fn storing_again_with_different_casing_replaces_the_entry() {
        let store = ArchivePassword::new();
        store.set(&PathBuf::from(r"C:\Temp\A.zip"), Some("old".to_string()));
        store.set(&PathBuf::from(r"c:\temp\a.zip"), Some("new".to_string()));

        assert_eq!(
            store.password_for(Path::new(r"C:\Temp\A.zip")),
            Some("new".to_string())
        );
        assert_eq!(
            store.password_for(Path::new(r"c:\temp\a.zip")),
            Some("new".to_string())
        );

        store.set(&PathBuf::from(r"C:\TEMP\A.ZIP"), None);
        assert!(
            store.is_empty(),
            "綴り違いで忘れたのに片方の項目が残っている"
        );
    }

    /// UI が指したパスと provider が受け取るパスで綴りが揺れても同じ書庫として引けること
    /// （#1502 の `lookup_ignores_path_case` と同じ材料。非 ASCII も畳む）。
    #[test]
    fn lookup_ignores_path_case() {
        let store = ArchivePassword::new();
        store.set(&PathBuf::from(r"C:\ärchiv\a.zip"), Some("pw".to_string()));
        assert_eq!(
            store.password_for(Path::new(r"C:\Ärchiv\a.zip")),
            Some("pw".to_string()),
            "手入力の表記で入れた鍵が、実体表記の展開に届いていない"
        );
    }

    /// 未対サロゲートを含むパス。`lead` を変えると、`String` を経由する実装では
    /// **同じ `U+FFFD` へ潰れて区別できなくなる**別々のパスになる（#1563 の材料）。
    fn lone_surrogate_archive(lead: u16) -> PathBuf {
        use std::os::windows::ffi::OsStringExt;

        let mut wide: Vec<u16> = r"C:\work\".encode_utf16().collect();
        wide.push(lead);
        wide.extend(".zip".encode_utf16());
        PathBuf::from(std::ffi::OsString::from_wide(&wide))
    }

    /// **未対サロゲートだけが違う 2 つの書庫は別物として扱う**（#1563 の契約 × #1397）。
    ///
    /// 引き当てキーを `to_string_lossy()` で作ると両方 `U+FFFD` へ潰れて同じ書庫に見え、
    /// 片方に入れた鍵が**もう片方の展開にも使われる**。鍵は打ち間違いを起こしうる値なので、
    /// 漏れた先で「合っているように見えて実は別の書庫の鍵」という状態を作らせない。
    #[test]
    fn archives_differing_only_in_a_lone_surrogate_are_distinct() {
        let a = lone_surrogate_archive(0xD800);
        let b = lone_surrogate_archive(0xD801);
        assert_eq!(
            a.to_string_lossy(),
            b.to_string_lossy(),
            "前提: lossy 変換では区別できない 2 つのパス"
        );

        let store = ArchivePassword::new();
        store.set(&a, Some("pw".to_string()));
        assert_eq!(store.password_for(&a), Some("pw".to_string()));
        assert_eq!(
            store.password_for(&b),
            None,
            "指していない書庫へ鍵が漏れている"
        );
    }

    /// 空のパスワード（鍵なしの書庫を明示）も値として預かれる。`None`（未預かり）と混ぜない。
    #[test]
    fn an_empty_password_is_still_a_stored_value() {
        let store = ArchivePassword::new();
        store.set(Path::new(r"C:\a.zip"), Some(String::new()));
        assert_eq!(
            store.password_for(Path::new(r"C:\a.zip")),
            Some(String::new())
        );
        assert!(!store.is_empty());
    }

    /// 尋ねられた `(名前, retry)` を記録し、用意した答えを順に返す委譲先。
    struct RecordingUi {
        asked: Mutex<Vec<(String, bool)>>,
        answers: Mutex<Vec<Option<String>>>,
    }

    impl RecordingUi {
        fn new(answers: Vec<Option<String>>) -> Self {
            Self {
                asked: Mutex::new(Vec::new()),
                // 先頭から取り出すので逆順に積む。
                answers: Mutex::new(answers.into_iter().rev().collect()),
            }
        }

        fn asked(&self) -> Vec<(String, bool)> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl JobUiDelegate for RecordingUi {
        fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
            OverwriteChoice::Overwrite
        }

        fn ask_archive_password(&self, archive_name: &str, retry: bool) -> Option<String> {
            self.asked
                .lock()
                .unwrap()
                .push((archive_name.to_string(), retry));
            self.answers.lock().unwrap().pop().flatten()
        }
    }

    /// **覚えている鍵があるあいだは尋ねない。** 尋ねてしまうと、同じ書庫を続けて展開・閲覧する
    /// たびにプロンプトが出る。
    #[test]
    fn a_stored_password_is_reused_without_asking() {
        let store = ArchivePassword::new();
        let archive = PathBuf::from(r"C:\secret.zip");
        store.set(&archive, Some("pw".to_string()));

        let ui = RecordingUi::new(vec![]);
        let source = JobArchivePassword::new(&store, &ui);

        assert_eq!(source.password(&archive, false), Some("pw".to_string()));
        assert!(ui.asked().is_empty(), "覚えているのに尋ねている");
    }

    /// 覚えていなければ尋ね、**渡す名前はファイル名だけ**（パス全体ではない）。
    #[test]
    fn an_unknown_archive_is_asked_about_by_file_name() {
        let store = ArchivePassword::new();
        let ui = RecordingUi::new(vec![Some("typed".to_string())]);
        let source = JobArchivePassword::new(&store, &ui);

        assert_eq!(
            source.password(Path::new(r"C:\deep\path\secret.zip"), false),
            Some("typed".to_string())
        );
        assert_eq!(ui.asked(), vec![("secret.zip".to_string(), false)]);
    }

    /// **尋ねただけでは覚えない。** 入力された時点で覚えると、打ち間違いが次の一覧・
    /// プレビューへ引き継がれ、その書庫が開けないままになる。
    #[test]
    fn asking_alone_does_not_store_the_answer() {
        let store = ArchivePassword::new();
        let archive = PathBuf::from(r"C:\secret.zip");
        let ui = RecordingUi::new(vec![Some("typed".to_string())]);
        let source = JobArchivePassword::new(&store, &ui);

        source.password(&archive, false);
        assert!(store.is_empty(), "通ったか分からない鍵を覚えている");

        source.accept(&archive, "typed");
        assert_eq!(store.password_for(&archive), Some("typed".to_string()));
    }

    /// **拒否された鍵は覚えたまま尋ねない。** 捨てないと、この書庫は以後の一覧・プレビューでも
    /// 同じ鍵で失敗し続け、指定し直す手段が無くなる。
    #[test]
    fn a_rejected_password_is_forgotten_before_asking_again() {
        let store = ArchivePassword::new();
        let archive = PathBuf::from(r"C:\secret.zip");
        store.set(&archive, Some("wrong".to_string()));

        let ui = RecordingUi::new(vec![Some("right".to_string())]);
        let source = JobArchivePassword::new(&store, &ui);

        assert_eq!(source.password(&archive, true), Some("right".to_string()));
        assert_eq!(ui.asked(), vec![("secret.zip".to_string(), true)]);
        assert!(
            store.is_empty(),
            "拒否された鍵が預かりに残っている（次の閲覧も同じ鍵で失敗する）"
        );
    }

    /// 中断（`None`）は覚えるものが何も無い。前に預かっていた鍵も戻さない。
    #[test]
    fn a_cancelled_prompt_leaves_nothing_stored() {
        let store = ArchivePassword::new();
        let archive = PathBuf::from(r"C:\secret.zip");
        store.set(&archive, Some("wrong".to_string()));

        let ui = RecordingUi::new(vec![None]);
        let source = JobArchivePassword::new(&store, &ui);

        assert_eq!(source.password(&archive, true), None);
        assert!(store.is_empty());
    }
}
