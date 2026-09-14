//! シングルインスタンス IPC のワイヤープロトコル。
//!
//! 第 2 インスタンスから第 1 インスタンスへ渡すコマンドを [`IpcCommand`] として型付けし、
//! JSON（`serde_json`）でシリアライズする。第 1 インスタンス自身の起動引数も同じ
//! `IpcCommand` に落として UI スレッドへ渡すため、外部起動の入口はこの 1 型に集約される。
//!
//! Dolphin の `org.freedesktop.FileManager1`（`ShowFolders` / `ShowItems` /
//! `ShowItemProperties`）に対応する 3 コマンドと、引数なし二重起動時に既存ウィンドウを
//! 前面化する [`IpcCommand::Activate`] を持つ。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 外部アプリ / コマンドライン / 二重起動から第 1 インスタンスへ渡す要求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IpcCommand {
    /// 各フォルダーを新規タブで開く（Dolphin `ShowFolders` 相当）。
    ShowFolders(Vec<PathBuf>),
    /// 親フォルダーを開き、対象アイテムを選択する（Dolphin `ShowItems` 相当）。
    ShowItems(Vec<PathBuf>),
    /// 各アイテムのプロパティシートを開く（Dolphin `ShowItemProperties` 相当）。
    ShowItemProperties(Vec<PathBuf>),
    /// 既存ウィンドウを前面化する（引数なしの二重起動時）。
    Activate,
    /// 新しいトップレベルウィンドウを建て、各フォルダーをそのタブとして開く（#798）。
    /// 空なら config の起動時の判断（前回のセッション / 固定フォルダー / ホーム）で開く。
    /// argv の `--new-window` スイッチが起こす。ファイルと混ざっていても「親を開いて選択」
    /// はしない（ディレクトリ判定の前にスイッチで分岐する）。
    NewWindow(Vec<PathBuf>),
}

impl IpcCommand {
    /// `IpcCommand` を JSON 文字列へシリアライズする。
    pub fn serialize(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// JSON 文字列から `IpcCommand` を復元する。
    pub fn deserialize(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 各バリアントが JSON ラウンドトリップで同値に戻ることを保証する。
    #[test]
    fn round_trip_all_variants() {
        let cases = vec![
            IpcCommand::ShowFolders(vec![
                PathBuf::from(r"C:\Users\foo\Downloads"),
                PathBuf::from(r"D:\work"),
            ]),
            IpcCommand::ShowItems(vec![PathBuf::from(r"C:\Users\foo\Downloads\bar.zip")]),
            IpcCommand::ShowItemProperties(vec![PathBuf::from(r"C:\a.txt")]),
            IpcCommand::Activate,
            IpcCommand::NewWindow(vec![PathBuf::from(r"C:\a")]),
            IpcCommand::NewWindow(vec![]),
        ];
        for cmd in cases {
            let json = cmd.serialize().expect("serialize");
            let back = IpcCommand::deserialize(&json).expect("deserialize");
            assert_eq!(cmd, back, "round trip mismatch for {cmd:?}");
        }
    }

    /// 空のパスリストも壊れずにラウンドトリップする（引数の縮退ケース）。
    #[test]
    fn round_trip_empty_paths() {
        let cmd = IpcCommand::ShowFolders(vec![]);
        let json = cmd.serialize().expect("serialize");
        assert_eq!(IpcCommand::deserialize(&json).expect("deserialize"), cmd);
    }

    /// バックスラッシュを含む Windows パスが JSON を通して保持される。
    #[test]
    fn preserves_windows_backslashes() {
        let p = PathBuf::from(r"C:\Program Files\App\data file.txt");
        let cmd = IpcCommand::ShowItems(vec![p.clone()]);
        let json = cmd.serialize().expect("serialize");
        match IpcCommand::deserialize(&json).expect("deserialize") {
            IpcCommand::ShowItems(paths) => assert_eq!(paths, vec![p]),
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    /// 不正な JSON は Err になる（受信側でのフォールバック判定に使う）。
    #[test]
    fn rejects_invalid_json() {
        assert!(IpcCommand::deserialize("not json at all").is_err());
    }
}
