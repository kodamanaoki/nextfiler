//! 復元の鍵（`CloudProvider::trash_one` が返す `Option<PathBuf>`）まわりの契約（#2713）。
//!
//! 鍵が元パスと別物になる／鍵が無い provider を、HTTP を一切叩かない最小の stub で表す。
//! Google Drive は `trash == src` なので、鍵と元パスの取り違えはそちらのテストでは見えない。

use super::*;
use crate::domain::auth::ServiceType;
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use std::sync::Mutex;

/// `trashes_restorably` を宣言する stub。`trash_one` は `key://<元パスの末尾>` を鍵として返すが、
/// 名前に `nokey` を含む項目だけは鍵なし（`None`、Dropbox のフォルダー相当）にする。
/// `untrash_one` に届いた `(src, trash)` を記録する。
#[derive(Default)]
struct KeyStub {
    untrashed: Mutex<Vec<(PathBuf, PathBuf)>>,
}

fn unsupported<T: Send + 'static>() -> impl Future<Output = Result<T, AppError>> + Send {
    std::future::ready(Err(AppError::Unsupported))
}

impl CloudProvider for KeyStub {
    fn create() -> Self {
        Self::default()
    }

    fn base_url(&self) -> String {
        "http://stub.invalid".to_string()
    }

    fn list_page<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _parent: &'a Path,
        _cursor: Option<String>,
    ) -> impl Future<Output = Result<(Vec<FileItem>, Option<String>), AppError>> + Send + 'a {
        unsupported()
    }

    fn get_metadata<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _path: &'a Path,
    ) -> impl Future<Output = Result<FileItem, AppError>> + Send + 'a {
        unsupported()
    }

    fn create_dir<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _parent_path: &'a Path,
        _name: &'a str,
    ) -> impl Future<Output = Result<PathBuf, AppError>> + Send + 'a {
        unsupported()
    }

    fn create_file<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _parent_path: &'a Path,
        _base_name: &'a str,
    ) -> impl Future<Output = Result<PathBuf, AppError>> + Send + 'a {
        unsupported()
    }

    fn rename<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _target: &'a Path,
        _new_name: &'a str,
        _modified: Option<SystemTime>,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a {
        unsupported()
    }

    fn trashes_restorably(&self) -> bool {
        true
    }

    fn trash_one<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> impl Future<Output = Result<Option<PathBuf>, AppError>> + Send + 'a {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let key = (!name.contains("nokey")).then(|| PathBuf::from(format!("key://{name}")));
        std::future::ready(Ok(key))
    }

    fn untrash_one<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        src: &'a Path,
        trash: &'a Path,
        _cancel: Option<&'a AtomicBool>,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a {
        self.untrashed
            .lock()
            .unwrap()
            .push((src.to_path_buf(), trash.to_path_buf()));
        std::future::ready(Ok(()))
    }

    fn delete_one<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _path: &'a Path,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a {
        unsupported()
    }

    fn copy_one<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _src: &'a Path,
        _dest_parent: &'a Path,
        _new_name: Option<&'a str>,
        _modified: Option<SystemTime>,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a {
        unsupported()
    }

    fn move_one<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _src: &'a Path,
        _dest_parent: &'a Path,
        _new_name: Option<&'a str>,
        _modified: Option<SystemTime>,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a {
        unsupported()
    }

    fn find_existing<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _dir: &'a Path,
        _name: &'a str,
    ) -> impl Future<Output = Result<Option<FileItem>, AppError>> + Send + 'a {
        unsupported()
    }

    fn open_read(
        &self,
        _http: &CloudHttp<'_>,
        _path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        Err(AppError::Unsupported)
    }

    fn open_write(
        &self,
        _http: &CloudHttp<'_>,
        _path: &Path,
        _size_hint: Option<u64>,
        _progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        _cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        Err(AppError::Unsupported)
    }

    fn item_name(&self, path: &Path, _names: Option<&[String]>, _index: usize) -> String {
        path.display().to_string()
    }

    fn duplicate_parent<'a>(&self, src: &'a Path, _dest_dir: &'a Path) -> &'a Path {
        src
    }
}

fn stub_fs() -> RestCloudFileSystem<KeyStub> {
    RestCloudFileSystem::<KeyStub>::new(auth_service_with_token("t", ServiceType::GoogleDrive))
}

/// 鍵のない項目が 1 件でもあれば、その削除全体を戻せない記録にする（材料なし）。消えたことの印
/// （`deleted`）は 2 件とも残す。落ちる条件: 鍵のある 1 件だけを材料に載せる実装
/// （`build_delete_record` が鍵の無い項目を記録から黙って落とす）。
#[test]
fn delete_partial_without_key_drops_all_material() {
    let fs = stub_fs();
    let paths = vec![PathBuf::from("/r/a.txt"), PathBuf::from("/r/nokey.txt")];
    let (outcome, result) = fs.delete_items_partial(&paths, None, None, None, None);
    result.expect("delete should succeed");
    assert!(outcome.trashed.is_empty(), "一部だけの材料を載せない");
    assert_eq!(outcome.deleted, paths);
    assert!(outcome.deleted_any);
}

/// 全項目が鍵を持つときは、元パス（`src`）と鍵（`trash`）を別々に材料へ載せる。
/// 落ちる条件: `trash` に元パスをそのまま入れる実装。
#[test]
fn delete_partial_with_keys_carries_src_and_key() {
    let fs = stub_fs();
    let paths = vec![PathBuf::from("/r/a.txt"), PathBuf::from("/r/b.txt")];
    let (outcome, result) = fs.delete_items_partial(&paths, None, None, None, None);
    result.expect("delete should succeed");
    assert_eq!(
        outcome.trashed,
        vec![
            TrashedItem {
                src: PathBuf::from("/r/a.txt"),
                trash: PathBuf::from("key://a.txt"),
            },
            TrashedItem {
                src: PathBuf::from("/r/b.txt"),
                trash: PathBuf::from("key://b.txt"),
            },
        ]
    );
}

/// `untrash_one` へは `src` と `trash` の両方が届き、実績（`restored`）は鍵で返る。
/// 落ちる条件: `src` を落として `trash` を 2 回渡す実装、`restored` に `src` を積む実装。
#[test]
fn restore_trashed_passes_src_and_trash_to_untrash_one() {
    let fs = stub_fs();
    let items = vec![TrashedItem {
        src: PathBuf::from("/orig/a.txt"),
        trash: PathBuf::from("key://1"),
    }];
    let (outcome, result) = fs.restore_trashed(&items, None, None, None);
    result.expect("restore should succeed");
    assert_eq!(
        *fs.provider.untrashed.lock().unwrap(),
        vec![(PathBuf::from("/orig/a.txt"), PathBuf::from("key://1"))]
    );
    assert_eq!(outcome.restored, vec![PathBuf::from("key://1")]);
    assert!(outcome.gone.is_empty());
}
