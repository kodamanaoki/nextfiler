//! The contract around the restore key (the `Option<PathBuf>` returned by
//! `CloudProvider::trash_one`) (#2713).
//!
//! Providers whose key differs from the original path, or that have no key, are represented by a
//! minimal stub that never hits HTTP. Google Drive has `trash == src`, so mixing up the key and
//! the original path is not visible in its tests.

use super::*;
use crate::domain::auth::ServiceType;
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use std::sync::Mutex;

/// A stub that declares `trashes_restorably`. `trash_one` returns `key://<last component of the
/// original path>` as the key, but only an item whose name contains `nokey` gets no key (`None`,
/// the equivalent of a Dropbox folder). It records the `(src, trash)` that reached `untrash_one`.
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

    fn removes_empty_dirs(&self) -> bool {
        true
    }
}

fn stub_fs() -> RestCloudFileSystem<KeyStub> {
    RestCloudFileSystem::<KeyStub>::new(auth_service_with_token("t", ServiceType::GoogleDrive))
}

/// If even one item has no key, the whole deletion becomes a record that cannot be undone (no
/// material). The marks of having disappeared (`deleted`) are kept for both items. Fails when:
/// an implementation that puts only the one item with a key into the material
/// (`build_delete_record` silently drops the item without a key from the record).
#[test]
fn delete_partial_without_key_drops_all_material() {
    let fs = stub_fs();
    let paths = vec![PathBuf::from("/r/a.txt"), PathBuf::from("/r/nokey.txt")];
    let (outcome, result) = fs.delete_items_partial(&paths, None, None, None, None);
    result.expect("delete should succeed");
    assert!(outcome.trashed.is_empty(), "do not carry partial material");
    assert_eq!(outcome.deleted, paths);
    assert!(outcome.deleted_any);
}

/// When every item has a key, the original path (`src`) and the key (`trash`) are put into the
/// material separately. Fails when: an implementation that puts the original path into `trash`
/// as is.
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

/// Both `src` and `trash` reach `untrash_one`, and the results (`restored`) come back as the key.
/// Fails when: an implementation that drops `src` and passes `trash` twice, or one that
/// accumulates `src` into `restored`.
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

/// `RestCloudFileSystem` forwards the provider's `removes_empty_dirs` declaration (#3404). The stub
/// declares `true` while the trait default is `false`. Fails when: the forwarding is missing (the
/// `WritableFileSystem` default `false` is returned).
#[test]
fn removes_empty_dirs_forwards_the_provider_declaration() {
    use crate::domain::file_system::WritableFileSystem;
    assert!(WritableFileSystem::removes_empty_dirs(&stub_fs()));
}
