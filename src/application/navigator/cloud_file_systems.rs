use crate::domain::FileSystem;
use std::sync::{Arc, RwLock};

/// アプリ全体で共有するクラウド `FileSystem` インスタンスの保管庫。
///
/// アカウント/サービスごとに 1 スロットを持ち、アプリ起動時に 1 つだけ生成して
/// `Arc` で `WindowServices` とすべての [`FileSystemRouter`](super::FileSystemRouter)
/// が共有する。これにより同一アカウントはどのペイン/タブからでも **同じ**
/// `Arc<dyn FileSystem>` に解決され、`Arc::ptr_eq`（インスタンス同一性）が
/// 「同一ファイルシステムか」の確実な判定軸になる（UI の同一フォルダー判定・
/// ネイティブ転送可否の双方で利用）。
///
/// スロットの投入/破棄はログイン/ログアウト（presentation 層）と、ルーターの
/// 遅延生成（未投入かつ認証済みのとき）が行う。本型は get/set のみを持つ
/// 共有ストレージで、生成ロジックや認証は持たない。
#[derive(Default)]
pub struct CloudFileSystems {
    inner: RwLock<Slots>,
}

#[derive(Default)]
struct Slots {
    sharepoint: Option<Arc<dyn FileSystem>>,
    onedrive_business: Option<Arc<dyn FileSystem>>,
    onedrive_personal: Option<Arc<dyn FileSystem>>,
    google_drive: Option<Arc<dyn FileSystem>>,
    dropbox: Option<Arc<dyn FileSystem>>,
}

macro_rules! cloud_slot_accessors {
    ($field:ident, $getter:ident, $setter:ident) => {
        /// 現在のインスタンスを返す（未投入なら `None`）。遅延生成は行わない。
        pub fn $getter(&self) -> Option<Arc<dyn FileSystem>> {
            self.inner.read().unwrap().$field.clone()
        }

        /// インスタンスを投入/破棄する（`Some` で投入、`None` で破棄）。
        pub fn $setter(&self, fs: Option<Arc<dyn FileSystem>>) {
            self.inner.write().unwrap().$field = fs;
        }
    };
}

impl CloudFileSystems {
    pub fn new() -> Self {
        Self::default()
    }

    cloud_slot_accessors!(sharepoint, sharepoint, set_sharepoint);
    cloud_slot_accessors!(onedrive_business, onedrive_business, set_onedrive_business);
    cloud_slot_accessors!(onedrive_personal, onedrive_personal, set_onedrive_personal);
    cloud_slot_accessors!(google_drive, google_drive, set_google_drive);
    cloud_slot_accessors!(dropbox, dropbox, set_dropbox);
}
