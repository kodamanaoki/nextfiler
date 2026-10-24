//! WPD（Windows Portable Devices）＝ MTP/PTP デバイスのファイルシステム（#1401）。
//!
//! USB でつないだスマホ・デジタルカメラを `wpd://<デバイス名>/<ストレージ>/…` として扱う。
//! 接続型 FS 基盤（#890、[`crate::infrastructure::connection_filesystem`]）の
//! [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider) を WPD COM API で
//! 実装し、[`ConnectionPool`] + [`ConnectionFileSystem`] と組み合わせて `Arc<dyn FileSystem>` を得る。
//!
//! シェル名前空間（エクスプローラーの「PC」配下に出る端末）を経由しないのは、シェル項目から
//! 中身を読み書きする経路（`ShellFileSystem` の `open_read` / `as_writable`）が無く、MTP の
//! 解析名（`\\?\usb#…`）が `\` を含んで親の計算も崩れるため。
//!
//! - [`com`] — WPD COM の薄い層（列挙・開く・読み書き・削除・改名）。
//! - [`object_tree`] — デバイス内パス → オブジェクト ID の解決とキャッシュ。
//! - [`provider`] — `ConnectionProvider` の WPD 実装（1 デバイスぶん）。
//! - [`transfer`] — 転送ストリームの `Read` / `Write` 橋渡し。
//! - [`devices`] — 接続中デバイスの列挙と名前付け、`wpd://` の解決。
//!
//! [`ConnectionPool`]: crate::infrastructure::connection_filesystem::ConnectionPool
//! [`ConnectionFileSystem`]: crate::infrastructure::connection_filesystem::ConnectionFileSystem

mod com;
mod devices;
mod object_tree;
mod provider;
mod transfer;

pub use devices::{
    DeviceChanges, WpdDeviceEntry, WpdDevices, connected_devices, diff_device_snapshots,
    try_connected_devices,
};
pub use provider::WPD_SCHEME;
