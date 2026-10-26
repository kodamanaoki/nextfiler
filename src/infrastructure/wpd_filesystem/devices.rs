//! 接続中の WPD デバイスの共有ホルダー（#1401）。
//!
//! アプリ全体で 1 インスタンスを [`Arc`] 共有し、`wpd://<デバイス名>/…` の解決
//! （[`FileSystem`] の取得）と、`devices://` に並べるデバイス一覧を担う。
//!
//! 他の接続型ホルダー（`SftpConnections` 等）と違い、**保存する接続も資格情報も無い**。
//! デバイスはつながっていれば OS が列挙するので、解決のたびに列挙して名前で引く。
//!
//! # デバイス名
//!
//! URL のホスト部は利用者向けの名前（フレンドリ名）にする——アドレスバーで読めて手で打て、
//! 履歴にもそのまま残る。同じ名前の端末が 2 台つながっていたら、PnP ID の順で 2 台目以降に
//! ` (2)`, ` (3)` … を付ける（[`assign_names`]）。PnP ID は端末のシリアル番号を含むので、
//! 同じ 2 台がつながっている限り、抜き差ししても同じ側に同じ名前が付く。
//!
//! ただし名前は**そのときつながっている顔ぶれ**で決まる。同名の端末が後から加わる・外れると、
//! 既存の端末の名前が ` (2)` 付きへ（あるいはその逆へ）変わり、開いていたタブや履歴の
//! `wpd://名前/…` は別の端末を指しうる。名前が変わった端末の FS は作り直す（[`WpdDevices::resolve`]）
//! ——古い名前を持ったままの FS を使い回すと、一覧の各行が古い名前（＝別の端末）の場所を名乗る。

use super::com::{DeviceInfo, enumerate_devices};
use super::provider::{WPD_SCHEME, WpdProvider};
use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::connection_filesystem::{ConnectionFileSystem, ConnectionPool};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// プールの接続確立へ渡す値。WPD の `Open` にはタイムアウトを指定する口が無く、`connect` は
/// これを使わない——**WPD の操作に上限は掛かっていない**（応答しない端末を待つのはドライバー任せ）。
/// プールの構築に値が要るので、他の接続型と同じ値を置いてある。
const TIMEOUT: Duration = Duration::from_secs(30);
/// プールに残すセッション数。MTP は 1 デバイスへの要求を直列に処理するので多くは要らない。
const MAX_IDLE: usize = 2;
/// フレンドリ名が取れなかったデバイスの名前。
const FALLBACK_NAME: &str = "Device";

/// `devices://` に並べる 1 台。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WpdDeviceEntry {
    /// URL のホスト部に使う名前（重複時は連番付き）。
    pub name: String,
    /// 端末の同一性（#2758）。名前は顔ぶれでずれるので、抜き差しの前後の突き合わせはこちらで行う。
    pub pnp_id: String,
}

/// 抜き差しの前後の列挙の差（#2758、[`diff_device_snapshots`]）。名前はどれも URL のホスト部。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceChanges {
    /// 抜かれた端末の（前回の）名前。
    pub gone: Vec<String>,
    /// つながったままで名前がずれた端末の（前回の名前, 今回の名前）。同名の端末が加わる・外れると
    /// 連番（` (2)`）が付け替わる（[`assign_names`]）。
    pub renamed: Vec<(String, String)>,
    /// 新しくつながった端末の（今回の）名前。
    pub arrived: Vec<String>,
}

impl DeviceChanges {
    pub fn is_empty(&self) -> bool {
        self.gone.is_empty() && self.renamed.is_empty() && self.arrived.is_empty()
    }
}

/// 前回と今回の列挙を **PnP ID で**突き合わせる（#2758）。
///
/// 名前で突き合わせない理由はモジュール doc のとおり: 同名の端末が加わると既存の端末の名前が
/// ` (2)` へずれ、名前が同じでも別の端末を指しうる。
pub fn diff_device_snapshots(old: &[WpdDeviceEntry], new: &[WpdDeviceEntry]) -> DeviceChanges {
    let new_by_id: HashMap<&str, &str> = new
        .iter()
        .map(|d| (d.pnp_id.as_str(), d.name.as_str()))
        .collect();
    let old_ids: HashSet<&str> = old.iter().map(|d| d.pnp_id.as_str()).collect();
    let mut changes = DeviceChanges::default();
    for d in old {
        match new_by_id.get(d.pnp_id.as_str()) {
            None => changes.gone.push(d.name.clone()),
            Some(name) if *name != d.name => {
                changes.renamed.push((d.name.clone(), (*name).to_string()))
            }
            Some(_) => {}
        }
    }
    changes.arrived = new
        .iter()
        .filter(|d| !old_ids.contains(d.pnp_id.as_str()))
        .map(|d| d.name.clone())
        .collect();
    changes
}

/// 列挙結果に URL 用の名前を付ける。順序は PnP ID 順。
///
/// 名前の中の `/` と `\` は `_` にする（パスの区切りと読まれるため）。同じ名前（大文字小文字を
/// 区別しない）が続いたら ` (2)` から番号を振る。番号付きの名前が別の端末の実名と重なる場合は
/// 次の番号へ進む。
pub(crate) fn assign_names(mut devices: Vec<DeviceInfo>) -> Vec<(DeviceInfo, String)> {
    devices.sort_by_key(|d| d.pnp_id.to_lowercase());
    let bases: Vec<String> = devices
        .iter()
        .map(|d| {
            let cleaned = d.friendly_name.trim().replace(['/', '\\'], "_");
            if cleaned.is_empty() {
                FALLBACK_NAME.to_string()
            } else {
                cleaned
            }
        })
        .collect();
    let mut taken: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(devices.len());
    for (device, base) in devices.into_iter().zip(bases) {
        let mut name = base.clone();
        let mut n = 2;
        // 照合（`resolve` と `VirtualPath` の等価）と同じく ASCII の大文字小文字だけを畳む。
        while taken.contains(&name.to_ascii_lowercase()) {
            name = format!("{base} ({n})");
            n += 1;
        }
        taken.insert(name.to_ascii_lowercase());
        out.push((device, name));
    }
    out
}

/// 接続中のデバイスを名前付きで返す（`devices://` の子）。デバイスとは通信しない。
///
/// ホルダーの状態を使わないので自由関数にしてある（セクションの記述子は関数ポインターで
/// 子を作り、ホルダーを捕まえられない。`wsl_distributions` と同じ形）。列挙に失敗したら
/// ログに残して空を返す——セクションを開けなくするほどの失敗ではない。
pub fn connected_devices() -> Vec<WpdDeviceEntry> {
    try_connected_devices().unwrap_or_else(|e| {
        log::warn!("WPD: cannot enumerate devices: {e}");
        Vec::new()
    })
}

/// [`connected_devices`] の失敗を返す版（#2758）。抜き差しの差分は、列挙の失敗を「0 台」と
/// 読むと全台を「抜けた」と扱ってしまうので、こちらを使って失敗なら差分を当てない。
pub fn try_connected_devices() -> Result<Vec<WpdDeviceEntry>, AppError> {
    Ok(assign_names(enumerate_devices()?)
        .into_iter()
        .map(|(device, name)| WpdDeviceEntry {
            name,
            pnp_id: device.pnp_id,
        })
        .collect())
}

/// PnP ID → （作ったときの名前, 生成済み [`FileSystem`]）。
type BuiltByDevice = HashMap<String, (String, Arc<dyn FileSystem>)>;

/// 接続中の WPD デバイスの共有ホルダー。
pub struct WpdDevices {
    /// PnP ID → （作ったときの名前, 生成済み [`FileSystem`]）。同じデバイスへはセッションの
    /// プールを使い回す。名前が変わったら作り直す（モジュール doc）。
    cache: RwLock<BuiltByDevice>,
}

impl Default for WpdDevices {
    fn default() -> Self {
        Self::new()
    }
}

impl WpdDevices {
    pub fn new() -> Self {
        Self {
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// `fs` がこのホルダーの作ったどの端末の FS か（PnP ID）。作っていない FS なら `None`（#2758）。
    ///
    /// タブが映している端末は URL の名前ではなく、掴んでいる FS で決まる——抜いた端末のタブは
    /// URL を変えずに残り、その間に同じ名前を別の端末が引き継ぎうる。
    pub fn device_id_of(&self, fs: &Arc<dyn FileSystem>) -> Option<String> {
        let target = Arc::as_ptr(fs) as *const ();
        self.cache.read().ok()?.iter().find_map(|(id, (_, built))| {
            (Arc::as_ptr(built) as *const () == target).then(|| id.clone())
        })
    }

    /// テスト用: 端末 `pnp_id` の FS を `name` で作った状態にする。
    #[cfg(test)]
    pub fn insert_for_test(&self, pnp_id: &str, name: &str, fs: Arc<dyn FileSystem>) {
        self.cache
            .write()
            .unwrap()
            .insert(pnp_id.to_string(), (name.to_string(), fs));
    }

    /// テスト用の空のホルダー（共有ホルダーを配る引数リレーのテストが使う）。
    #[cfg(test)]
    pub fn for_test() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// `wpd://<name>/` の [`FileSystem`] を返す。つながっていなければ
    /// [`AppError::DeviceNotConnected`]。
    ///
    /// この時点ではデバイスを開かない（プールの遅延接続）。
    pub fn resolve(&self, name: &str) -> Result<Arc<dyn FileSystem>, AppError> {
        let named = assign_names(enumerate_devices()?);
        let Some((device, name)) = named
            .into_iter()
            .find(|(_, n)| n.eq_ignore_ascii_case(name) || n == name)
        else {
            return Err(AppError::DeviceNotConnected(name.to_string()));
        };
        let cached = |cache: &BuiltByDevice| {
            cache
                .get(&device.pnp_id)
                .filter(|(built_as, _)| *built_as == name)
                .map(|(_, fs)| fs.clone())
        };
        if let Some(fs) = self.cache.read().ok().and_then(|c| cached(&c)) {
            return Ok(fs);
        }
        let Ok(mut cache) = self.cache.write() else {
            return Ok(Self::build(&device, &name));
        };
        // 競争で先に（同じ名前で）作られていたらそちらを使う（プールを 2 つ作らない）。
        if let Some(fs) = cached(&cache) {
            return Ok(fs);
        }
        let fs = Self::build(&device, &name);
        cache.insert(device.pnp_id, (name, fs.clone()));
        Ok(fs)
    }

    fn build(device: &DeviceInfo, name: &str) -> Arc<dyn FileSystem> {
        let profile = ConnectionProfile {
            scheme: WPD_SCHEME.to_string(),
            host: name.to_string(),
            port: None,
            path: None,
            username: None,
            domain: None,
            display_name: Some(device.friendly_name.clone()),
            credential_kind: None,
        };
        let provider = WpdProvider::new(device.pnp_id.clone(), name.to_string());
        let pool = ConnectionPool::with_config(provider, profile, None, TIMEOUT, MAX_IDLE);
        Arc::new(ConnectionFileSystem::new(pool))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, name: &str) -> DeviceInfo {
        DeviceInfo {
            pnp_id: id.to_string(),
            friendly_name: name.to_string(),
        }
    }

    fn names(devices: Vec<DeviceInfo>) -> Vec<String> {
        assign_names(devices).into_iter().map(|(_, n)| n).collect()
    }

    /// 同じフレンドリ名の 2 台目以降に連番が付く。
    #[test]
    fn duplicate_names_get_numbered() {
        assert_eq!(
            names(vec![
                dev("b", "Pixel 8"),
                dev("a", "Pixel 8"),
                dev("c", "pixel 8")
            ]),
            vec!["Pixel 8", "Pixel 8 (2)", "pixel 8 (3)"]
        );
    }

    /// 列挙順が変わっても、同じ端末には同じ名前が付く（PnP ID 順で決める）。
    #[test]
    fn numbering_is_stable_across_enumeration_order() {
        let forward = assign_names(vec![dev("usb#1", "Cam"), dev("usb#2", "Cam")]);
        let backward = assign_names(vec![dev("usb#2", "Cam"), dev("usb#1", "Cam")]);
        assert_eq!(forward, backward);
        assert_eq!(forward[1].0.pnp_id, "usb#2");
        assert_eq!(forward[1].1, "Cam (2)");
    }

    /// 連番付きの名前が別の端末の実名と重なれば次の番号へ進む。
    #[test]
    fn numbered_name_skips_real_name() {
        assert_eq!(
            names(vec![dev("a", "X"), dev("b", "X (2)"), dev("c", "X")]),
            vec!["X", "X (2)", "X (3)"]
        );
    }

    /// パス区切りは名前に残さない。空の名前は既定名に。
    #[test]
    fn separators_and_empty_names_are_cleaned() {
        assert_eq!(
            names(vec![dev("a", "A/B\\C"), dev("b", "  ")]),
            vec!["A_B_C", FALLBACK_NAME]
        );
    }

    fn entry(id: &str, name: &str) -> WpdDeviceEntry {
        WpdDeviceEntry {
            name: name.to_string(),
            pnp_id: id.to_string(),
        }
    }

    /// 抜かれた端末は前回の名前で、加わった端末は今回の名前で返る。
    #[test]
    fn diff_reports_gone_and_arrived() {
        let changes = diff_device_snapshots(
            &[entry("a", "Pixel"), entry("b", "Cam")],
            &[entry("b", "Cam"), entry("c", "Phone")],
        );
        assert_eq!(
            changes,
            DeviceChanges {
                gone: vec!["Pixel".into()],
                renamed: vec![],
                arrived: vec!["Phone".into()],
            }
        );
    }

    /// 同名の端末が加わって既存の端末の名前がずれたら、名前でなく PnP ID で追う: 既存の端末は
    /// 改名、加わった端末が旧名を引き継ぐ。名前で突き合わせると「Pixel は変化なし」になる。
    #[test]
    fn diff_tracks_name_shift_by_pnp_id() {
        let old = [entry("usb#2", "Pixel")];
        let new = assign_names(vec![dev("usb#2", "Pixel"), dev("usb#1", "Pixel")])
            .into_iter()
            .map(|(d, name)| WpdDeviceEntry {
                name,
                pnp_id: d.pnp_id,
            })
            .collect::<Vec<_>>();
        let changes = diff_device_snapshots(&old, &new);
        assert_eq!(
            changes,
            DeviceChanges {
                gone: vec![],
                renamed: vec![("Pixel".into(), "Pixel (2)".into())],
                arrived: vec!["Pixel".into()],
            }
        );
    }

    /// 顔ぶれが同じなら空（並びが違っても）。
    #[test]
    fn diff_of_same_devices_is_empty() {
        let changes = diff_device_snapshots(
            &[entry("a", "A"), entry("b", "B")],
            &[entry("b", "B"), entry("a", "A")],
        );
        assert!(changes.is_empty(), "{changes:?}");
    }

    /// 1 台が外れて同名のもう 1 台の連番が外れる（`Pixel (2)` → `Pixel`）。
    #[test]
    fn diff_tracks_number_removed_when_twin_leaves() {
        let changes = diff_device_snapshots(
            &[entry("usb#1", "Pixel"), entry("usb#2", "Pixel (2)")],
            &[entry("usb#2", "Pixel")],
        );
        assert_eq!(
            changes,
            DeviceChanges {
                gone: vec!["Pixel".into()],
                renamed: vec![("Pixel (2)".into(), "Pixel".into())],
                arrived: vec![],
            }
        );
    }

    /// つながっていない名前は接続ダイアログへ誘導するエラーでなく専用のエラー。
    #[test]
    fn unknown_device_is_not_connected() {
        let devices = WpdDevices::new();
        let err = devices
            .resolve("NextFiler test device that is never connected")
            .err()
            .expect("no such device");
        assert!(matches!(err, AppError::DeviceNotConnected(_)), "{err:?}");
    }

    /// 実機（`#[ignore]`）: アプリと同じ経路（`WpdDevices::resolve` → `ConnectionFileSystem`）で
    /// 既存ファイルを上書きする。8192 バイトずつ書き、`flush` で確定する（job_manager と同じ形）。
    /// 他の実機テストと並行させると端末が `ERROR_BUSY` を返すので `--test-threads=1` で回す。
    #[test]
    #[ignore]
    fn live_overwrite_through_filesystem() {
        use crate::domain::file_system::collect_directory;
        use std::io::Write;
        use std::path::Path;

        let Some(entry) = connected_devices().into_iter().next() else {
            eprintln!("WPD device not connected; skipped");
            return;
        };
        let devices = WpdDevices::new();
        let fs = devices.resolve(&entry.name).unwrap();
        let w = fs.as_writable().unwrap();
        let storages = collect_directory(fs.as_ref(), Path::new("/")).unwrap();
        let storage = format!("/{}", storages[0].name);
        let dir = format!("{storage}/nextfiler-live-fs-test");
        // 前の回が落ちて残したものは消してから作り直す。
        if fs.try_exists(Path::new(&dir)).unwrap() {
            w.delete_items_permanently(&[std::path::PathBuf::from(&dir)], None, None, None, None)
                .unwrap();
        }
        w.create_dir(Path::new(&storage), "nextfiler-live-fs-test", None)
            .unwrap();
        let file = format!("{dir}/small.bin");
        let body: Vec<u8> = (0..307_200u32).map(|i| (i % 251) as u8).collect();
        for round in 0..2 {
            let t = std::time::Instant::now();
            eprintln!("round {round}: open_write");
            let mut writer = w
                .open_write(Path::new(&file), Some(body.len() as u64), None, None)
                .unwrap();
            eprintln!("round {round}: writing ({:?})", t.elapsed());
            for chunk in body.chunks(8192) {
                writer.write_all(chunk).unwrap();
            }
            eprintln!("round {round}: flush ({:?})", t.elapsed());
            writer.flush().unwrap();
            drop(writer);
            eprintln!("round {round}: done ({:?})", t.elapsed());
            let listed = collect_directory(fs.as_ref(), Path::new(&dir)).unwrap();
            // 同名を作らせない端末でも、上書きのたびに 1 件のまま中身が入れ替わる。
            assert_eq!(listed.len(), 1, "{listed:?}");
            assert_eq!(listed[0].name, "small.bin");
            assert_eq!(listed[0].size, body.len() as u64);
        }
        w.delete_items_permanently(&[std::path::PathBuf::from(&dir)], None, None, None, None)
            .unwrap();
        assert!(!fs.try_exists(Path::new(&dir)).unwrap());
    }

    /// 実機（`#[ignore]`）: 同じ端末の中のコピー（#2796）を、ジョブと同じストリーミング経路
    /// （`cross_fs_copy_items`）で新規・上書きの 2 回流す。出所を読み切らずに流すと、
    /// ダウンロードを開いたままの `begin_upload`（上書きは退避の改名）が `ERROR_BUSY` で拒まれる。
    #[test]
    #[ignore]
    fn live_copy_within_device_through_streaming() {
        use crate::application::job_manager::cross_fs_copy_items;
        use crate::domain::file_system::collect_directory;
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        use crate::tests::mocks::FixedChoiceDelegate;
        use std::io::{Read, Write};
        use std::path::{Path, PathBuf};

        let Some(entry) = connected_devices().into_iter().next() else {
            eprintln!("WPD device not connected; skipped");
            return;
        };
        let devices = WpdDevices::new();
        let fs = devices.resolve(&entry.name).unwrap();
        let w = fs.as_writable().unwrap();
        let storages = collect_directory(fs.as_ref(), Path::new("/")).unwrap();
        let storage = format!("/{}", storages[0].name);
        let dir = format!("{storage}/nextfiler-live-copy-test");
        if fs.try_exists(Path::new(&dir)).unwrap() {
            w.delete_items_permanently(&[PathBuf::from(&dir)], None, None, None, None)
                .unwrap();
        }
        w.create_dir(Path::new(&storage), "nextfiler-live-copy-test", None)
            .unwrap();
        w.create_dir(Path::new(&dir), "dest", None).unwrap();
        let src = PathBuf::from(format!("{dir}/data.bin"));
        let body: Vec<u8> = (0..1_048_576u32).map(|i| (i % 251) as u8).collect();
        let mut writer = w
            .open_write(&src, Some(body.len() as u64), None, None)
            .unwrap();
        writer.write_all(&body).unwrap();
        writer.flush().unwrap();
        drop(writer);

        let dest_dir = PathBuf::from(format!("{dir}/dest"));
        let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
        for round in ["new", "overwrite"] {
            let t = std::time::Instant::now();
            let mut conflict = ConflictResolver::new(&ui, false);
            let (_, _, result) = cross_fs_copy_items(
                vec![src.clone()],
                None,
                None,
                fs.clone(),
                dest_dir.clone(),
                fs.clone(),
                &|_| {},
                None,
                &mut conflict,
                false,
                None,
                None,
            );
            eprintln!("{round}: {result:?} ({:?})", t.elapsed());
            result.unwrap();
            let listed = collect_directory(fs.as_ref(), &dest_dir).unwrap();
            assert_eq!(listed.len(), 1, "{round}: {listed:?}");
            assert_eq!(listed[0].name, "data.bin");
            assert_eq!(listed[0].size, body.len() as u64);
        }
        let mut copied = Vec::new();
        fs.open_read(Path::new(&format!("{dir}/dest/data.bin")))
            .unwrap()
            .read_to_end(&mut copied)
            .unwrap();
        assert_eq!(copied, body);
        w.delete_items_permanently(&[PathBuf::from(&dir)], None, None, None, None)
            .unwrap();
    }

    /// 実機（`#[ignore]`）: 同じ端末の中の分割・結合（#2800）を、ジョブと同じ
    /// `file_split::split_file` / `join_files` で流す。出所を読みながらパートを書く（分割）・
    /// 出力を開いたままパートを読む（結合）と `ERROR_BUSY` で拒まれる。300 KiB ずつに分けるので
    /// 最後のパートは端数（申告した長さより短く書くと確定しない）。
    #[test]
    #[ignore]
    fn live_split_join_within_device() {
        use crate::application::file_split::{join_files, split_file};
        use crate::domain::file_system::collect_directory;
        use std::io::{Read, Write};
        use std::path::{Path, PathBuf};

        let Some(entry) = connected_devices().into_iter().next() else {
            eprintln!("WPD device not connected; skipped");
            return;
        };
        let devices = WpdDevices::new();
        let fs = devices.resolve(&entry.name).unwrap();
        let w = fs.as_writable().unwrap();
        let storages = collect_directory(fs.as_ref(), Path::new("/")).unwrap();
        let storage = format!("/{}", storages[0].name);
        let dir = format!("{storage}/nextfiler-live-split-test");
        if fs.try_exists(Path::new(&dir)).unwrap() {
            w.delete_items_permanently(&[PathBuf::from(&dir)], None, None, None, None)
                .unwrap();
        }
        w.create_dir(Path::new(&storage), "nextfiler-live-split-test", None)
            .unwrap();
        let src = PathBuf::from(format!("{dir}/data.bin"));
        let body: Vec<u8> = (0..1_048_576u32).map(|i| (i % 251) as u8).collect();
        let mut writer = w
            .open_write(&src, Some(body.len() as u64), None, None)
            .unwrap();
        writer.write_all(&body).unwrap();
        writer.flush().unwrap();
        drop(writer);

        let t = std::time::Instant::now();
        let parts = split_file(
            fs.as_ref(),
            &src,
            "data.bin",
            Path::new(&dir),
            body.len() as u64,
            300 * 1024,
            "300 KiB",
            None,
            None,
        );
        eprintln!("split: {parts:?} ({:?})", t.elapsed());
        assert_eq!(parts.unwrap().len(), 4);

        // 元のファイルを退けてから、同じフォルダーで結合する（出力名の衝突を避ける）。
        w.rename(&src, "original.bin", None).unwrap();
        let t = std::time::Instant::now();
        let joined = join_files(
            fs.as_ref(),
            "data.bin.001",
            Path::new(&dir),
            "data.bin",
            None,
            None,
        );
        eprintln!("join: {joined:?} ({:?})", t.elapsed());
        let joined = joined.unwrap();
        let mut back = Vec::new();
        fs.open_read(&joined)
            .unwrap()
            .read_to_end(&mut back)
            .unwrap();
        assert_eq!(back, body);
        w.delete_items_permanently(&[PathBuf::from(&dir)], None, None, None, None)
            .unwrap();
    }
}
