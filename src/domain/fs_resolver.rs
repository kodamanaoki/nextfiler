//! ロケーション（[`VirtualPath`]）を、その場所を実際に読める [`FileSystem`] へ解決する
//! 一方向の入口（#652 / #1318）。
//!
//! ローカルしか読まない実装は `local_fs` を直接持てば済むが、クラウド
//! （Google Drive / OneDrive / SharePoint / Dropbox / Box）や接続型 FS を読むには、認証済み
//! トークン・接続キャッシュを抱えたその FS が要る。生成は遅延・認証依存で、その配線は
//! `SchemeProvider` レジストリ（application 層）が既に持っている。**そこへ戻って解決する
//! ための入口**がこのトレイトで、infrastructure 側の疑似 FS が application 層の具体
//! レジストリに依存しないようにする。
//!
//! # 使う側は 3 つある
//!
//! - **検索の起点**（`search://` のバックエンド, #652）… 1 回だけ解決し、以後はその 1 つの
//!   基底 FS を走査・委譲に使う。
//! - **タグ集約の項目**（`tag://{id}`, #1318）… **項目ごとに**解決する。付与されたアイテムは
//!   あらゆる場所にあるので、1 つの基底では表せない。実体は続く `get_item` が引くので、
//!   門番を持たない [`resolve_location_unverified`](
//!   LocationFileSystemResolver::resolve_location_unverified) を使う（#2142）。
//! - **タグ掃除**（#1319 / #2138）… 付与キーごとに背景スレッドで解決し、`try_exists` で
//!   実体を確かめる。集約の項目と同じ理由で門番なしの `resolve_location_unverified` を使う。
//!
//! 門番つきの [`resolve_location`](LocationFileSystemResolver::resolve_location) を引くのは
//! 検索の起点だけ。
//!
//! 使う側ごとに別々のトレイトを持たせない（かつては `SearchBaseResolver` という検索専用の
//! 名前だった）のは、**同じ 1 つの実装**（`SchemeLocationResolver`）が全部に答えるため。
//! 名前とメソッドを分けると、片方の契約だけを直したときにもう片方が取り残される。
//!
//! # 1 回の走査の中では同じ書庫の FS を共有する（#2146）
//!
//! トレイト自身は現在地の文脈を渡さない（下記）が、タグ集約の列挙とタグ掃除は**付与キーを
//! まとめて走査する**ので、同じ書庫（`archive_path`）を指すキーが N 件あれば書庫 FS を N 回
//! 作ることになる。走査する側は [`ScopedLocationResolver`] で包み、**その走査の中だけ**
//! `archive_path` ごとに FS を共有する。
//!
//! 効くのは**ネスト書庫**——共有しないと項目ごとに親を開いて内側を一時ファイルへ書き出す
//! （`spill_to_temp`）。物理書庫の FS 生成は provider を選んで構造体を組むだけで I/O が無く、
//! 続く `get_item` / `try_exists` が項目ごとに書庫を開いて親を列挙するのは**共有しても変わらない**
//! （`ArchiveFileSystem` はエントリの記憶を持たない）。物理書庫の再オープンを減らすのは別の話。

use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use std::sync::Arc;

/// ロケーションを、そこを読める [`FileSystem`] へ解決する。
///
/// 解決は「まだどこにも居ない時点」の解決と同じ扱いで、**現在地の文脈は渡さない**。対象は
/// 現在地と無関係に URL から復元されるためで、アーカイブ FS の再利用のような文脈依存の
/// 最適化を効かせる根拠が無い（#1199 と同じ理由）。
pub trait LocationFileSystemResolver: Send + Sync {
    /// `location` を読める `FileSystem` を返す。未ログイン・未設定のクラウドでは、その
    /// 場所へ直接ナビゲートしたときと**同じエラー**を返す。
    fn resolve_location(&self, location: &VirtualPath) -> Result<Arc<dyn FileSystem>, AppError>;

    /// `location` の**場所**を読める `FileSystem` を返すが、`location` 自身の実在は確かめない
    /// （#2138）。[`resolve_location`](Self::resolve_location) は書庫（`archive://`）と
    /// シェル（`shell://`）で「そのパスが在るか」の門番を持ち、無ければ `PathNotFound` を
    /// 返す。呼ぶ側が自分で実在を引くとき（タグ集約の項目は `get_item`、タグ掃除は
    /// `try_exists`。#2142 / #2138）はその門番が二重になり、
    /// 書庫では同じ書庫を 2 回開くうえ、門番の `Err` と「確かに無い」の区別が呼ぶ側に
    /// 届かない。エラーの契約は `resolve_location` と同じ（未ログイン・未設定は同じ `Err`）。
    fn resolve_location_unverified(
        &self,
        location: &VirtualPath,
    ) -> Result<Arc<dyn FileSystem>, AppError>;
}

/// 1 回の走査（タグ集約の列挙・タグ掃除）の範囲で、同じ書庫を指すキーの書庫 FS を共有する
/// 解決口（#2146）。
///
/// [`LocationFileSystemResolver`] は現在地の文脈を持たないので、`archive://` のキーを解決する
/// たびに `ArchiveSchemeProvider` が書庫 FS を作り直す。走査の 1 回ぶんをこの型で包むと、
/// `VirtualPath::Archive` の `archive_path` が **`==` で等しい**（navigator が同一書庫内の
/// 移動で FS を再利用するときと同じ比較）キーは、最初に解決した FS をそのまま返す。
///
/// # `ResolveContext::current` を埋める形にしない理由（#1199 との違い）
///
/// #1199 の事故は「解決対象自身を現在地として渡す」形で、パスだけを見る再利用条件が真になり
/// **その書庫の FS ではない FS** が返った。ここで表に入る FS は、その `archive_path` を持つ
/// キーを実際に解決して得たものだけなので、返るのは必ずその書庫の FS である。
///
/// # 走査をまたいでは持たない
///
/// 表の寿命はこの値の寿命＝走査 1 回。列挙のたびに作り直すのは、書庫ファイルが差し替わっても
/// 古い FS を返し続けないため（navigator が「現在地なし」を同じパスとして扱わないのと同じ
/// 理由）。解決の失敗は表に入れない——次のキーで改めて解決し、その `Err` を呼ぶ側へ返す。
///
/// 裏返しに、走査のあいだは解決したすべての書庫 FS（ネストなら一時ディレクトリごと）が
/// 生き続ける。キーごとに drop していた以前より一時ファイルの同時滞留は増えるが、書庫の
/// 種類ぶん（キーの件数ではない）で、走査が終われば全部消える。
///
/// 書庫以外のバリアントは素通し。クラウド・接続型の FS は provider 側が接続ごとに保持して
/// おり、解決は表引きなので共有する意味が無い。
pub struct ScopedLocationResolver<'a> {
    inner: &'a dyn LocationFileSystemResolver,
    /// `archive_path` → その書庫の FS。`VirtualPath` は `Hash` を持たないので線形探索
    /// （走査 1 回に現れる書庫の種類は少ない）。
    archives: Vec<(VirtualPath, Arc<dyn FileSystem>)>,
}

impl<'a> ScopedLocationResolver<'a> {
    pub fn new(inner: &'a dyn LocationFileSystemResolver) -> Self {
        Self {
            inner,
            archives: Vec::new(),
        }
    }

    /// [`LocationFileSystemResolver::resolve_location_unverified`] と同じ契約で、書庫の
    /// キーだけはこの走査の中で解決済みの FS を共有する。
    pub fn resolve_unverified(
        &mut self,
        location: &VirtualPath,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let VirtualPath::Archive { archive_path, .. } = location else {
            return self.inner.resolve_location_unverified(location);
        };
        if let Some((_, fs)) = self
            .archives
            .iter()
            .find(|(known, _)| known == archive_path.as_ref())
        {
            return Ok(fs.clone());
        }
        let fs = self.inner.resolve_location_unverified(location)?;
        self.archives
            .push((archive_path.as_ref().clone(), fs.clone()));
        Ok(fs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// 解決のたびに新しい FS を作って返し、呼び出しを記録する解決口。`fail` に前方一致する
    /// キーは `Err` を返す。
    struct FreshEveryTime {
        calls: Mutex<Vec<String>>,
        fail: Vec<String>,
    }

    impl FreshEveryTime {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                fail: Vec::new(),
            }
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl LocationFileSystemResolver for FreshEveryTime {
        fn resolve_location(
            &self,
            location: &VirtualPath,
        ) -> Result<Arc<dyn FileSystem>, AppError> {
            panic!(
                "走査は門番つきの resolve_location を通らない: {}",
                location.to_canonical_url()
            );
        }
        fn resolve_location_unverified(
            &self,
            location: &VirtualPath,
        ) -> Result<Arc<dyn FileSystem>, AppError> {
            let url = location.to_canonical_url();
            self.calls.lock().unwrap().push(url.clone());
            if self.fail.iter().any(|f| url.starts_with(f.as_str())) {
                return Err(AppError::Io(std::io::Error::from_raw_os_error(59)));
            }
            Ok(Arc::new(MockFileSystem::new(vec![])))
        }
    }

    const A_ZIP: &str = r"C:\x\a.zip";
    const B_ZIP: &str = r"C:\x\b.zip";
    const NAS_ZIP: &str = r"L:\nas\b.zip";

    fn in_zip(zip: &str, name: &str) -> VirtualPath {
        VirtualPath::from_archive(PathBuf::from(zip), PathBuf::from(name))
    }

    /// 同じ書庫のキーは 1 スコープの中で 1 回だけ解決し、同じ FS を返す（#2146）。
    ///
    /// 表を引かずに毎回 inner を呼ぶ変異（呼び出し 5 回）と、`archive_path` でなくキー全体で
    /// 比較する変異（同じく 5 回）で落ちる。書庫が違えば別の FS を作り、物理のキーは素通し。
    #[test]
    fn keys_in_the_same_archive_share_one_fs_within_a_scope() {
        let inner = FreshEveryTime::new();
        let mut scope = ScopedLocationResolver::new(&inner);

        let x = scope.resolve_unverified(&in_zip(A_ZIP, "x.txt")).unwrap();
        let y = scope.resolve_unverified(&in_zip(A_ZIP, "y.txt")).unwrap();
        let z = scope
            .resolve_unverified(&in_zip(A_ZIP, r"sub\z.txt"))
            .unwrap();
        let w = scope.resolve_unverified(&in_zip(B_ZIP, "w.txt")).unwrap();
        scope
            .resolve_unverified(&VirtualPath::Physical(PathBuf::from(r"C:\x\plain.txt")))
            .unwrap();

        assert!(
            Arc::ptr_eq(&x, &y) && Arc::ptr_eq(&x, &z),
            "a.zip の 3 件は同じ FS"
        );
        assert!(!Arc::ptr_eq(&x, &w), "b.zip は別の FS");
        assert_eq!(
            inner.calls(),
            vec![
                "archive:///C:/x/a.zip!/x.txt".to_string(),
                "archive:///C:/x/b.zip!/w.txt".to_string(),
                "file:///C:/x/plain.txt".to_string(),
            ],
            "書庫ごとに最初のキーで 1 回だけ解決し、物理は素通し"
        );
    }

    /// スコープをまたいでは共有しない。書庫ファイルが差し替わっても、次の列挙は開き直す。
    #[test]
    fn a_new_scope_opens_the_archive_again() {
        let inner = FreshEveryTime::new();
        let key = in_zip(A_ZIP, "x.txt");

        let first = ScopedLocationResolver::new(&inner)
            .resolve_unverified(&key)
            .unwrap();
        let second = ScopedLocationResolver::new(&inner)
            .resolve_unverified(&key)
            .unwrap();

        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(inner.calls().len(), 2);
    }

    /// 解決の失敗は表に入れない。同じ書庫の次のキーは改めて解決し、その `Err` を返す。
    #[test]
    fn a_failed_resolution_is_not_shared() {
        let mut inner = FreshEveryTime::new();
        inner.fail = vec!["archive:///L:/nas/b.zip".to_string()];
        let mut scope = ScopedLocationResolver::new(&inner);

        assert!(scope.resolve_unverified(&in_zip(NAS_ZIP, "x.txt")).is_err());
        assert!(scope.resolve_unverified(&in_zip(NAS_ZIP, "y.txt")).is_err());

        assert_eq!(
            inner.calls().len(),
            2,
            "失敗した書庫は次のキーでも解決を試みる"
        );
    }
}
