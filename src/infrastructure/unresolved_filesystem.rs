//! まだ解決できていない場所の埋め草 FS（#1802）。
//!
//! タブは 1 枚ごとに `current_fs: Arc<dyn FileSystem>` を持つので、**何も掴んでいない状態を
//! 表現できない**。前回終了時に開いていたクラウド／接続型のタブは、ログイン・接続の前に
//! 復元されうるため、そこでスキーム解決が失敗する。
//!
//! 以前はそこを `local_fs` で埋めていた。落ちないための最後の砦ではあるが**正しい答えでは
//! ない**——そのタブは「Dropbox の URL を現在地に持ちながら、ローカル FS を掴んでいる」状態に
//! なり、
//!
//! - タブ名がローカル FS の `Path::file_name()`＝境界パスの綴り（`%E6%97%A5%E6%9C%AC%E8%AA%9E`）
//!   になる。アドレス欄・パンくずは `日本語` を出すので、1 つの場所に 2 通りの綴りが同時に見える。
//! - 列挙・転送はローカル FS が URL をローカルパスとして受けるため、Win32 の禁止文字（`:`）で
//!   「無効なファイル名です」になる。**ログインしていないことにも、入力が URL だったことにも
//!   触れないメッセージ**で、利用者の次の一手（ログイン・接続）へ繋がらない。
//!
//! この FS は代わりに**失敗した理由そのもの**を抱える。表示名は答えず
//! （`VirtualPath::file_name()` の 1 本道へ送る、#1791）、操作はすべて
//! [`AppError::Unresolved`] で止まる——包みの中身はスキーム固有の理由（未ログイン・未接続）
//! なので、利用者が見る文言は**同じ場所をアドレス欄へ直接打ったときと同一**になる。
//!
//! 書き込み能力（`as_writable` / `as_compressible` …）は既定の `None` のまま。解決できて
//! いない場所に書ける道理は無い。

use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, ListingSink};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// スキーム解決に失敗した場所を、理由ごと抱えて待つ読み取り専用の埋め草。
pub struct UnresolvedFileSystem {
    /// 解決が失敗した理由。`Arc` なのは、`AppError` が `Io(io::Error)` を持つため
    /// `Clone` できないから——操作のたびに所有権つきで返す必要がある。
    cause: Arc<AppError>,
}

impl UnresolvedFileSystem {
    pub fn new(cause: AppError) -> Self {
        Self {
            cause: Arc::new(cause),
        }
    }

    /// 抱えている理由を [`AppError::Unresolved`] に包んで返す。
    fn error(&self) -> AppError {
        AppError::Unresolved(self.cause.clone())
    }
}

impl FileSystem for UnresolvedFileSystem {
    fn list_directory(
        &self,
        _path: &Path,
        _sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        Err(self.error())
    }

    /// 「在る」とは言えない。**「無い」とも言っていない**のが要点で、`exists` の偽は
    /// 一意名の解決のように「空いているか」を尋ねる側にしか使われない。「無い」を根拠に
    /// 後戻りできない動作をする側は [`try_exists`](Self::try_exists) を使い、そちらは
    /// 理由ごと `Err` で答える。表示中フォルダーの消滅判定（`fs_path_presence`、#2164）も
    /// [`try_exists`](Self::try_exists) を見て、その `Err` を [`presence_from_app_error`] で
    /// 振り分ける——この FS の理由（未ログイン等）は「判定不能」＝在る側に倒れる。
    ///
    /// [`presence_from_app_error`]: crate::presentation::utils::presence_from_app_error
    fn exists(&self, _path: &Path) -> bool {
        false
    }

    /// 分からないので理由ごと `Err`（#2163）。既定の `Ok(self.exists(path))` は `Ok(false)`＝
    /// 「確かに無い」で、`try_exists` の契約（#2127）に反する。現状の消費側——タグ掃除は
    /// resolver 経由で埋め草を受け取らず、Undo の破棄は `as_shell_actionable` の関門で先に
    /// 抜ける——には届かないが、タブの `current_fs` から `try_exists` を引く消費側が増えた
    /// 時点で、未ログインのクラウドのタブが恒久削除の根拠になるので先に塞ぐ。消費側は `Err`
    /// を理由に関わらず「分からない」に倒す（`matches!(…, Ok(false))` / `?`）ので、抱えている
    /// 理由が `PathNotFound`（起動時に書庫ファイル自体が無かった等）でも「確かに無い」には
    /// ならない——解決時に掴んだ理由は今の実在を測っていない。
    fn try_exists(&self, _path: &Path) -> Result<bool, AppError> {
        Err(self.error())
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Err(self.error())
    }

    fn get_item(&self, _path: &Path) -> Result<FileItem, AppError> {
        Err(self.error())
    }

    /// **表示名は答えない。** ここで境界パスの綴りを返すと、ローカル FS で埋めていた頃と
    /// 同じ症状（タブだけ `%E6%…`）に戻る。`None` を返して
    /// `Navigator::get_display_name` の次の供給元＝`VirtualPath::file_name()` へ送る（#1791）。
    fn get_display_name(&self, _path: &Path) -> Option<String> {
        None
    }

    fn unresolved_cause(&self) -> Option<Arc<AppError>> {
        Some(self.cause.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileItem;

    struct Discard;
    impl ListingSink for Discard {
        fn push_batch(&mut self, _items: Vec<FileItem>) {}
    }

    fn dropbox_not_logged_in() -> UnresolvedFileSystem {
        UnresolvedFileSystem::new(AppError::DropboxError(
            "Dropbox is not configured or not logged in".to_string(),
        ))
    }

    /// **どの入口からでも同じ理由で止まる。** 1 つでも別の答えを返すと、そこだけが
    /// 「ログインしていない」に触れないエラー（あるいは黙った成功）になる。
    #[test]
    fn every_operation_reports_the_reason_it_could_not_be_resolved() {
        let fs = dropbox_not_logged_in();
        let path = Path::new("https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E");

        let errors = [
            fs.list_directory(path, &mut Discard, None).unwrap_err(),
            fs.list_drives().unwrap_err(),
            fs.get_item(path).unwrap_err(),
            fs.try_exists(path).unwrap_err(),
        ];
        for err in errors {
            assert!(
                matches!(err, AppError::Unresolved(_)),
                "解決を経ていないことが型に出ていない: {err:?}"
            );
            assert!(
                matches!(err.root_cause(), AppError::DropboxError(_)),
                "理由が別物になっている: {:?}",
                err.root_cause()
            );
        }
    }

    /// 表示名は答えない。ここで境界パスの綴りを返すと、ローカル FS で埋めていた頃と同じ
    /// 症状（タブだけ `%E6%…`）に戻る（#1791 / #1802）。
    #[test]
    fn it_does_not_answer_the_display_name() {
        let fs = dropbox_not_logged_in();
        assert_eq!(
            fs.get_display_name(Path::new(
                "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E"
            )),
            None
        );
    }

    /// 未解決であることは FS 自身から分かる（引き直しの判定はここを唯一の根拠にする）。
    #[test]
    fn it_declares_itself_unresolved() {
        assert!(dropbox_not_logged_in().unresolved_cause().is_some());
        assert!(!dropbox_not_logged_in().exists(Path::new("anything")));
    }

    /// `try_exists` は「確かに無い」（`Ok(false)`）を答えない（#2163）。`exists` の偽を既定の
    /// `try_exists` が `Ok` で包むと、タグ掃除・Undo の破棄の消費側（`matches!(…, Ok(false))`）
    /// が埋め草を「実体なし」に数える。**抱えている理由が `PathNotFound` でも同じ**——起動時に
    /// 書庫ファイルが無かったタブは、書庫が戻っても解決時の理由を抱えたままなので、それを
    /// 今の実在の答えにしてはならない。[`exists_from_lookup`] に通しても `Err` のまま
    /// （包みを剥がして `Ok(false)` に畳むと、この保証が消費側の 1 段先で失われる）。
    /// 未ログイン（`DropboxError`）側の `Err` と包みの型は
    /// [`every_operation_reports_the_reason_it_could_not_be_resolved`] が固定している。
    #[test]
    fn try_exists_does_not_claim_the_path_is_confirmed_missing() {
        use crate::domain::file_system::exists_from_lookup;

        let fs = UnresolvedFileSystem::new(AppError::PathNotFound(
            "Archive file not found: C:\\gone.zip".to_string(),
        ));
        let path = Path::new("archive:///C:/gone.zip!/dir");

        let result = fs.try_exists(path);
        assert!(
            matches!(result, Err(AppError::Unresolved(_))),
            "解決を経ていないことが型に出ていない: {result:?}"
        );

        let folded = exists_from_lookup(fs.try_exists(path));
        assert!(
            matches!(folded, Err(AppError::Unresolved(_))),
            "解決時の PathNotFound を今の「確かに無い」に畳んでいる: {folded:?}"
        );
    }
}
