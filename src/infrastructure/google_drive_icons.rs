//! Icons of Google-native files taken from Drive's static icon host (#3067).
//!
//! Without Google Drive for desktop no handler registers `.gdoc` & co., so the shell has no icon
//! for a Docs/Sheets/... row of `gdrive://` (#3066 covers the machines that have one). Drive serves
//! the icon of every kind at `https://drive-thirdparty.googleusercontent.com/<size>/type/<mime>`,
//! unauthenticated, the same URL its `iconLink` field carries.
//!
//! - **Only size 256 is requested.** The size segment is undocumented and only 16/32/48/64/128/256
//!   answer (20, 24 and 40 return 404, measured 2026-11-17), so 1.25x/1.5x displays would have no
//!   exact size anyway; one 256 px PNG (about 3.6 KB) is decoded down to whatever a view needs.
//! - **One fetch per MIME type per process**, from the icon role resolver's worker thread (never
//!   the UI thread). The rows are already listed with the generic icon when it runs, so a slow
//!   fetch only delays the icon swap, not the listing.
//! - **A disk copy** (`<data_dir>/cache/gdrive-icons/<kind>.png`) spares the fetch after a restart.
//!   One older than [`DISK_MAX_AGE`] is fetched again, and kept if that fetch fails.
//! - **A failure blocks every fetch for [`FAILURE_BACKOFF`]**: offline, each kind would otherwise
//!   stall its own resolver run for the timeout. The row keeps the generic icon.
//! - An unknown MIME type answers 200 with a generic picture, so a failure cannot be told from the
//!   status; only the kinds of [`GOOGLE_FILE_TYPES`](crate::domain::google_export::GOOGLE_FILE_TYPES)
//!   are ever requested, and a body that is not a decodable PNG counts as a failure.
//!
//! An icon is addressed by a **slot** carried as
//! [`IconRef::remote`](crate::application::item_model::IconRef::remote); [`RemoteIconCache::icon_for`]
//! turns a slot into an `HICON` of the requested size on the UI thread.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// How long a failed fetch keeps every kind from being fetched again.
pub(crate) const FAILURE_BACKOFF: Duration = Duration::from_secs(5 * 60);
/// The age past which the disk copy is fetched again (it stays in use if that fetch fails).
pub(crate) const DISK_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// The default icon host with the requested size (256, see the module documentation), followed by
/// the MIME type.
const DEFAULT_BASE_URL: &str = "https://drive-thirdparty.googleusercontent.com/256/type/";
/// A body larger than this is not an icon.
const MAX_ICON_BYTES: usize = 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Where the PNG of a kind comes from (the network in production, a fake in tests).
pub(crate) trait IconSource: Send + Sync {
    /// The PNG body for `mime`, or `None` on any failure (offline, timeout, non-PNG answer).
    fn fetch(&self, mime: &str) -> Option<Vec<u8>>;
}

/// The disk copy of the fetched PNGs.
pub(crate) trait IconStore: Send + Sync {
    /// The stored body and when it was written.
    fn load(&self, mime: &str) -> Option<(Vec<u8>, SystemTime)>;
    fn save(&self, mime: &str, bytes: &[u8]);
}

#[derive(Default)]
struct CacheState {
    /// The PNG body of each slot. A slot never changes once assigned.
    slots: Vec<Arc<[u8]>>,
    by_mime: HashMap<String, u32>,
    /// Fetches are skipped until then after a failure.
    blocked_until: Option<Instant>,
}

/// The process-wide cache of Drive's kind icons. See the module documentation.
pub(crate) struct RemoteIconCache {
    source: Box<dyn IconSource>,
    store: Box<dyn IconStore>,
    /// Whether a body can be used as an icon (decodes as an image). Injected so that the state
    /// tests need no COM.
    usable: fn(&[u8]) -> bool,
    state: Mutex<CacheState>,
    /// Serializes fetches, so two views listing the same kind at once fetch it once.
    fetching: Mutex<()>,
    /// `(slot, px)` → the `HICON` built for it (as `isize`: `HICON` is not `Send`). Never freed:
    /// it is bounded by the kinds × the sizes the views draw at.
    icons: Mutex<HashMap<(u32, i32), isize>>,
}

impl RemoteIconCache {
    pub(crate) fn new(
        source: Box<dyn IconSource>,
        store: Box<dyn IconStore>,
        usable: fn(&[u8]) -> bool,
    ) -> Self {
        Self {
            source,
            store,
            usable,
            state: Mutex::new(CacheState::default()),
            fetching: Mutex::new(()),
            icons: Mutex::new(HashMap::new()),
        }
    }

    /// The slot holding the icon of `mime`, fetching it if needed. `None` means "keep the generic
    /// icon". Blocks on the network, so it is called only from a worker thread.
    pub(crate) fn slot_for_mime(&self, mime: &str) -> Option<u32> {
        self.slot_for_mime_at(mime, Instant::now(), SystemTime::now())
    }

    fn slot_for_mime_at(&self, mime: &str, now: Instant, wall: SystemTime) -> Option<u32> {
        if let Some(&slot) = self.lock_state().by_mime.get(mime) {
            return Some(slot);
        }
        let _fetching = self.fetching.lock().unwrap_or_else(|e| e.into_inner());
        // Another thread may have resolved it while this one waited.
        if let Some(&slot) = self.lock_state().by_mime.get(mime) {
            return Some(slot);
        }
        let stored = self
            .store
            .load(mime)
            .filter(|(bytes, _)| is_png(bytes) && (self.usable)(bytes));
        let fresh = stored.as_ref().is_some_and(|(_, written)| {
            wall.duration_since(*written)
                .is_ok_and(|age| age <= DISK_MAX_AGE)
        });
        let body = if fresh {
            stored.map(|(bytes, _)| bytes)
        } else {
            let blocked = self
                .lock_state()
                .blocked_until
                .is_some_and(|until| now < until);
            let fetched = if blocked {
                None
            } else {
                self.source
                    .fetch(mime)
                    .filter(|bytes| is_png(bytes) && (self.usable)(bytes))
            };
            match fetched {
                Some(bytes) => {
                    self.store.save(mime, &bytes);
                    Some(bytes)
                }
                None => {
                    if !blocked {
                        self.lock_state().blocked_until = Some(now + FAILURE_BACKOFF);
                    }
                    // A stale disk copy beats the generic icon.
                    stored.map(|(bytes, _)| bytes)
                }
            }
        }?;
        let mut state = self.lock_state();
        let slot = state.slots.len() as u32;
        state.slots.push(Arc::from(body));
        state.by_mime.insert(mime.to_string(), slot);
        Some(slot)
    }

    /// An `HICON` of `px`×`px` for `slot`, **owned by the caller** (destroy it with
    /// `DestroyIcon`), or `None` if the slot is unknown or the image cannot be built. Built once per
    /// `(slot, px)` and copied on every call. Called on the UI thread (COM initialized).
    pub(crate) fn icon_for(
        &self,
        slot: u32,
        px: i32,
    ) -> Option<windows::Win32::UI::WindowsAndMessaging::HICON> {
        use windows::Win32::UI::WindowsAndMessaging::{CopyIcon, HICON};
        let px = px.clamp(1, 256);
        let mut icons = self.icons.lock().unwrap_or_else(|e| e.into_inner());
        let raw = match icons.get(&(slot, px)) {
            Some(&raw) => raw,
            None => {
                let body = self.lock_state().slots.get(slot as usize).cloned()?;
                let icon = build_icon(&body, px as u32)?;
                icons.insert((slot, px), icon.0 as isize);
                icon.0 as isize
            }
        };
        // SAFETY: `raw` is an icon this cache built and never destroys; `CopyIcon` makes the
        // caller's own copy.
        unsafe { CopyIcon(HICON(raw as *mut _)).ok() }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(PNG_SIGNATURE)
}

/// Whether `bytes` decodes as an image (the production check of [`RemoteIconCache::usable`]).
/// Runs on the resolver's worker thread, where COM is initialized.
fn decodes_as_image(bytes: &[u8]) -> bool {
    crate::infrastructure::wic_image::decode_image_to_bgra(bytes, 16).is_ok()
}

/// Builds an `HICON` of `size`×`size` from an image body (straight-alpha 32bpp, so the
/// anti-aliased edge keeps its color).
fn build_icon(bytes: &[u8], size: u32) -> Option<windows::Win32::UI::WindowsAndMessaging::HICON> {
    use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, HGDIOBJ};
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};
    let pixels = crate::infrastructure::wic_image::decode_image_to_bgra(bytes, size).ok()?;
    let side = size as i32;
    // SAFETY: `pixels` holds exactly `size * size * 4` bytes and the mask `size` rows of
    // word-aligned 1bpp bits. Both bitmaps are deleted after `CreateIconIndirect` copied them.
    unsafe {
        let color = CreateBitmap(side, side, 1, 32, Some(pixels.as_ptr() as *const _));
        if color.is_invalid() {
            return None;
        }
        let mask_bits = vec![0u8; (size.div_ceil(16) * 2 * size) as usize];
        let mask = CreateBitmap(side, side, 1, 1, Some(mask_bits.as_ptr() as *const _));
        if mask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(color.0));
            return None;
        }
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        icon
    }
}

/// Fetches from Drive's icon host.
struct HttpIconSource {
    base_url: String,
}

impl HttpIconSource {
    fn from_env() -> Self {
        // Debug builds can point the host elsewhere (e.g. an unreachable port) to check the
        // offline behaviour without taking the machine offline.
        #[cfg(debug_assertions)]
        if let Ok(base_url) = std::env::var("NEXTFILER_DEBUG_GOOGLE_ICON_BASE_URL") {
            return Self { base_url };
        }
        Self {
            base_url: DEFAULT_BASE_URL.to_string(),
        }
    }
}

impl IconSource for HttpIconSource {
    fn fetch(&self, mime: &str) -> Option<Vec<u8>> {
        let url = format!("{}{mime}", self.base_url);
        let client = crate::infrastructure::http_client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .ok()?;
        let result = crate::infrastructure::async_utils::block_on_async(async move {
            let response = client.get(&url).send().await.ok()?;
            if !response.status().is_success() {
                return None;
            }
            let is_png_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("image/png"));
            if !is_png_type {
                return None;
            }
            let body = response.bytes().await.ok()?;
            (body.len() <= MAX_ICON_BYTES).then(|| body.to_vec())
        });
        match result {
            Ok(Some(body)) => Some(body),
            _ => {
                log::warn!("google drive icon: fetching the icon of {mime} failed");
                None
            }
        }
    }
}

/// The disk copy under the app's data folder.
struct DiskIconStore {
    dir: PathBuf,
}

impl DiskIconStore {
    /// `application/vnd.google-apps.document` → `vnd.google-apps.document.png`.
    fn file_for(&self, mime: &str) -> PathBuf {
        let kind = mime.rsplit('/').next().unwrap_or(mime);
        let safe: String = kind
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.dir.join(format!("{safe}.png"))
    }
}

impl IconStore for DiskIconStore {
    fn load(&self, mime: &str) -> Option<(Vec<u8>, SystemTime)> {
        let path = self.file_for(mime);
        let written = std::fs::metadata(&path).ok()?.modified().ok()?;
        let bytes = std::fs::read(&path).ok()?;
        Some((bytes, written))
    }

    fn save(&self, mime: &str, bytes: &[u8]) {
        let path = self.file_for(mime);
        let result = std::fs::create_dir_all(&self.dir).and_then(|()| std::fs::write(&path, bytes));
        if let Err(e) = result {
            // Only the restart loses: the next run fetches again.
            log::warn!("google drive icon: could not save {}: {e}", path.display());
        }
    }
}

/// The cache shared by every view and both resolvers.
pub(crate) fn shared() -> &'static RemoteIconCache {
    static SHARED: OnceLock<RemoteIconCache> = OnceLock::new();
    SHARED.get_or_init(|| {
        RemoteIconCache::new(
            Box::new(HttpIconSource::from_env()),
            Box::new(DiskIconStore {
                dir: crate::infrastructure::app_paths::gdrive_icon_cache_dir(),
            }),
            decodes_as_image,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const DOC: &str = "application/vnd.google-apps.document";
    const SHEET: &str = "application/vnd.google-apps.spreadsheet";

    fn png(tag: u8) -> Vec<u8> {
        let mut body = PNG_SIGNATURE.to_vec();
        body.push(tag);
        body
    }

    #[derive(Clone, Default)]
    struct FakeSource {
        calls: Arc<AtomicUsize>,
        answer: Arc<Mutex<Option<Vec<u8>>>>,
    }

    impl FakeSource {
        fn answering(body: Option<Vec<u8>>) -> Self {
            let source = Self::default();
            *source.answer.lock().unwrap() = body;
            source
        }
        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl IconSource for FakeSource {
        fn fetch(&self, _mime: &str) -> Option<Vec<u8>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.answer.lock().unwrap().clone()
        }
    }

    /// The stored body and when it was written, by MIME type.
    type StoredFiles = HashMap<String, (Vec<u8>, SystemTime)>;

    #[derive(Clone, Default)]
    struct FakeStore {
        files: Arc<Mutex<StoredFiles>>,
        saves: Arc<AtomicUsize>,
    }

    impl IconStore for FakeStore {
        fn load(&self, mime: &str) -> Option<(Vec<u8>, SystemTime)> {
            self.files.lock().unwrap().get(mime).cloned()
        }
        fn save(&self, mime: &str, bytes: &[u8]) {
            self.saves.fetch_add(1, Ordering::SeqCst);
            self.files
                .lock()
                .unwrap()
                .insert(mime.to_string(), (bytes.to_vec(), SystemTime::now()));
        }
    }

    fn cache(source: &FakeSource, store: &FakeStore) -> RemoteIconCache {
        RemoteIconCache::new(Box::new(source.clone()), Box::new(store.clone()), |_| true)
    }

    fn body_of(cache: &RemoteIconCache, slot: u32) -> Vec<u8> {
        cache.lock_state().slots[slot as usize].to_vec()
    }

    #[test]
    fn remote_icon_fetched_once_per_mime() {
        let source = FakeSource::answering(Some(png(1)));
        let store = FakeStore::default();
        let cache = cache(&source, &store);
        let first = cache.slot_for_mime(DOC);
        assert!(first.is_some());
        assert_eq!(cache.slot_for_mime(DOC), first);
        assert_eq!(source.calls(), 1, "the second lookup must not fetch again");
        assert_eq!(store.saves.load(Ordering::SeqCst), 1);
        let other = cache.slot_for_mime(SHEET);
        assert_ne!(other, first, "each kind gets its own slot");
        assert_eq!(source.calls(), 2);
    }

    #[test]
    fn fetch_failure_falls_back_and_backs_off() {
        let source = FakeSource::answering(None);
        let store = FakeStore::default();
        let cache = cache(&source, &store);
        let t0 = Instant::now();
        let wall = SystemTime::now();
        assert_eq!(cache.slot_for_mime_at(DOC, t0, wall), None);
        assert_eq!(source.calls(), 1);
        // Within the backoff, no kind is fetched — offline must not stall every kind in turn.
        let soon = t0 + FAILURE_BACKOFF - Duration::from_secs(1);
        assert_eq!(cache.slot_for_mime_at(SHEET, soon, wall), None);
        assert_eq!(cache.slot_for_mime_at(DOC, soon, wall), None);
        assert_eq!(source.calls(), 1);
        // After it, a recovered network is used again.
        *source.answer.lock().unwrap() = Some(png(2));
        let later = t0 + FAILURE_BACKOFF + Duration::from_secs(1);
        assert!(cache.slot_for_mime_at(DOC, later, wall).is_some());
        assert_eq!(source.calls(), 2);
    }

    #[test]
    fn non_png_response_is_failure() {
        // An HTML error page (or anything not a PNG) never becomes an icon.
        let source = FakeSource::answering(Some(b"<html>404</html>".to_vec()));
        let store = FakeStore::default();
        let cache = cache(&source, &store);
        assert_eq!(cache.slot_for_mime(DOC), None);
        assert_eq!(
            store.saves.load(Ordering::SeqCst),
            0,
            "a bad body is not stored"
        );
    }

    #[test]
    fn undecodable_png_is_failure() {
        let source = FakeSource::answering(Some(png(1)));
        let store = FakeStore::default();
        let cache =
            RemoteIconCache::new(Box::new(source.clone()), Box::new(store.clone()), |_| false);
        assert_eq!(cache.slot_for_mime(DOC), None);
        assert_eq!(store.saves.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn disk_cache_hit_skips_fetch() {
        let source = FakeSource::answering(Some(png(9)));
        let store = FakeStore::default();
        store
            .files
            .lock()
            .unwrap()
            .insert(DOC.to_string(), (png(3), SystemTime::now()));
        let cache = cache(&source, &store);
        let slot = cache.slot_for_mime(DOC).expect("the disk copy is used");
        assert_eq!(
            source.calls(),
            0,
            "a fresh disk copy must not be fetched again"
        );
        assert_eq!(body_of(&cache, slot), png(3));
    }

    #[test]
    fn stale_disk_cache_used_when_refresh_fails() {
        let source = FakeSource::answering(None);
        let store = FakeStore::default();
        let written = SystemTime::now() - DISK_MAX_AGE - Duration::from_secs(60);
        store
            .files
            .lock()
            .unwrap()
            .insert(DOC.to_string(), (png(4), written));
        let cache = cache(&source, &store);
        let slot = cache
            .slot_for_mime(DOC)
            .expect("the stale copy beats the generic icon");
        assert_eq!(source.calls(), 1, "a stale copy is fetched again first");
        assert_eq!(body_of(&cache, slot), png(4));
    }

    #[test]
    fn stale_disk_cache_used_without_fetching_during_backoff() {
        let source = FakeSource::answering(None);
        let store = FakeStore::default();
        let written = SystemTime::now() - DISK_MAX_AGE - Duration::from_secs(60);
        store
            .files
            .lock()
            .unwrap()
            .insert(SHEET.to_string(), (png(6), written));
        let cache = cache(&source, &store);
        let (t0, wall) = (Instant::now(), SystemTime::now());
        assert_eq!(cache.slot_for_mime_at(DOC, t0, wall), None);
        assert_eq!(source.calls(), 1);
        let slot = cache
            .slot_for_mime_at(SHEET, t0 + Duration::from_secs(1), wall)
            .expect("the stale copy is used while fetching is blocked");
        assert_eq!(source.calls(), 1, "no fetch during the backoff");
        assert_eq!(body_of(&cache, slot), png(6));
    }

    #[test]
    fn stale_disk_cache_replaced_when_refresh_succeeds() {
        let source = FakeSource::answering(Some(png(5)));
        let store = FakeStore::default();
        let written = SystemTime::now() - DISK_MAX_AGE - Duration::from_secs(60);
        store
            .files
            .lock()
            .unwrap()
            .insert(DOC.to_string(), (png(4), written));
        let cache = cache(&source, &store);
        let slot = cache.slot_for_mime(DOC).unwrap();
        assert_eq!(body_of(&cache, slot), png(5));
        assert_eq!(store.saves.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn disk_store_names_the_file_after_the_kind() {
        let store = DiskIconStore {
            dir: PathBuf::from(r"C:\x"),
        };
        assert_eq!(
            store.file_for(DOC),
            PathBuf::from(r"C:\x\vnd.google-apps.document.png")
        );
        assert_eq!(
            store.file_for("application/../evil"),
            PathBuf::from(r"C:\x\evil.png"),
            "only the last segment is used"
        );
    }

    #[test]
    fn icon_for_builds_the_requested_size() {
        use windows::Win32::Graphics::Gdi::{BITMAP, DeleteObject, GetObjectW, HGDIOBJ};
        use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let source = FakeSource::answering(Some(tiny_png()));
        let cache = RemoteIconCache::new(
            Box::new(source.clone()),
            Box::new(FakeStore::default()),
            decodes_as_image,
        );
        let slot = cache.slot_for_mime(DOC).expect("a real PNG is usable");
        for px in [16, 24, 32] {
            let icon = cache.icon_for(slot, px).expect("the icon is built");
            unsafe {
                let mut info = ICONINFO::default();
                GetIconInfo(icon, &mut info).unwrap();
                let mut bm = BITMAP::default();
                GetObjectW(
                    HGDIOBJ(info.hbmColor.0),
                    std::mem::size_of::<BITMAP>() as i32,
                    Some(&mut bm as *mut _ as *mut _),
                );
                assert_eq!((bm.bmWidth, bm.bmHeight), (px, px));
                let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
                let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
                let _ = DestroyIcon(icon);
            }
        }
        assert!(
            cache.icon_for(slot + 1, 16).is_none(),
            "an unknown slot has no icon"
        );
    }

    /// Half of a 2×2 image is opaque red and half fully transparent black, as the transparent
    /// pixels of an icon PNG usually are. Decoded down to 1 px, the icon pixel must stay full red
    /// at half coverage: a naive straight-alpha interpolation would give half-intensity red (the
    /// black bleeding into the edge). The icon's straight-alpha bitmap depends on this.
    #[test]
    fn scaled_edge_keeps_its_color() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let row = [0u8, 0xFF, 0x00, 0x00, 0xFF, 0x00, 0x00, 0x00, 0x00];
        let pixels =
            crate::infrastructure::wic_image::decode_image_to_bgra(&png_2x2(&row.repeat(2)), 1)
                .unwrap_or_else(|_| panic!("decode must succeed"));
        let (b, g, r, a) = (pixels[0], pixels[1], pixels[2], pixels[3]);
        assert!((120..=135).contains(&a), "half coverage, got alpha {a}");
        assert!(
            r >= 250 && g <= 5 && b <= 5,
            "the edge must stay red, got {r},{g},{b}"
        );
    }

    /// A 2×2 opaque red RGBA PNG.
    fn tiny_png() -> Vec<u8> {
        // Each row: the filter byte (none) and two RGBA pixels.
        let row = [0u8, 0xFF, 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0xFF];
        png_2x2(&row.repeat(2))
    }

    /// A 2×2 8-bit RGBA PNG of the given raw scanlines (each a filter byte and two pixels; the
    /// IDAT is a stored zlib block).
    fn png_2x2(raw: &[u8]) -> Vec<u8> {
        fn crc32(data: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in data {
                crc ^= b as u32;
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        }
        fn adler32(data: &[u8]) -> u32 {
            let (mut a, mut b) = (1u32, 0u32);
            for &d in data {
                a = (a + d as u32) % 65521;
                b = (b + a) % 65521;
            }
            (b << 16) | a
        }
        fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let mut body = kind.to_vec();
            body.extend_from_slice(data);
            out.extend_from_slice(&body);
            out.extend_from_slice(&crc32(&body).to_be_bytes());
        }
        let mut zlib = vec![0x78, 0x01, 0x01];
        zlib.extend_from_slice(&(raw.len() as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(raw.len() as u16)).to_le_bytes());
        zlib.extend_from_slice(raw);
        zlib.extend_from_slice(&adler32(raw).to_be_bytes());
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&2u32.to_be_bytes());
        ihdr.extend_from_slice(&2u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        let mut out = PNG_SIGNATURE.to_vec();
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(&mut out, b"IDAT", &zlib);
        chunk(&mut out, b"IEND", &[]);
        out
    }
}
