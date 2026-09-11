//! 名前付きパイプによるシングルインスタンス検出と IPC 搬送。
//!
//! # 単一インスタンス判定（レースフリー）
//! 起動時に `FILE_FLAG_FIRST_PIPE_INSTANCE` 付きで [`CreateNamedPipeW`] を試みる。この旗は
//! 「同名パイプの最初のインスタンスでなければ作成を失敗させる」ため、named mutex を併用せずとも
//! 「最初に立ち上がった 1 プロセスだけがサーバーを保持できる」ことが OS レベルで保証される。
//! - 作成成功 → 自分が第 1 インスタンス（[`InstanceRole::Primary`]）。受信ループを回す。
//! - 作成失敗（`ERROR_ACCESS_DENIED` / `ERROR_PIPE_BUSY`）→ 既存インスタンスあり
//!   （[`InstanceRole::Secondary`]）。クライアントとしてコマンドを送って自身は終了する。
//!
//! # 搬送
//! 第 2 インスタンス（クライアント）は `std::fs` でパイプを開き、JSON 化した [`IpcCommand`] を
//! 書き込んで閉じる。第 1 インスタンス（サーバー）は 1 接続 = 1 コマンドで、`ConnectNamedPipe`
//! → EOF まで読取 → `DisconnectNamedPipe` を単一ハンドルで直列に繰り返す。低頻度用途のため
//! 複数インスタンスは張らず、1 本のパイプで十分。

use super::protocol::IpcCommand;
use crate::domain::error::AppError;
use std::io::Write;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    GetLastError, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, ReadFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::core::PCWSTR;

/// パイプ受信バッファのチャンクサイズ（コマンドは十数バイト〜数百バイト程度）。
const READ_CHUNK: usize = 4096;

/// クライアント接続失敗時のリトライ回数と間隔（サーバー起動直後の一瞬の未生成を吸収）。
const CLIENT_RETRIES: u32 = 20;
const CLIENT_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

/// 現在ユーザー向けのパイプ名を組み立てる（`\\.\pipe\nextfiler-<user>`）。
///
/// パイプ名前空間はマシングローバルなので、複数ユーザーの同時ログイン（RDP / 高速ユーザー
/// 切り替え）で衝突しないよう `USERNAME` で修飾する。名前として不正な文字は取り除き、取得
/// できない場合は固定名にフォールバックする。
pub fn pipe_name() -> String {
    let raw = std::env::var("USERNAME").unwrap_or_default();
    let sanitized: String = raw
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let user = if sanitized.is_empty() {
        "default".to_string()
    } else {
        sanitized
    };
    format!(r"\\.\pipe\nextfiler-{user}")
}

/// このプロセスがシングルインスタンスのどちら側かを表す。
pub enum InstanceRole {
    /// 第 1 インスタンス。保持するサーバーで受信ループを回す。
    Primary(PipeServer),
    /// 既存インスタンスあり（`ERROR_ACCESS_DENIED` / `ERROR_PIPE_BUSY`）。クライアントとして
    /// コマンドを送る。
    Secondary,
    /// パイプを作成できなかったが、既存インスタンスの有無も確定できない（予期しない
    /// `CreateNamedPipeW` エラー）。要求を握り潰さないよう、呼び出し側は単独通常起動へ
    /// フォールバックする（#487 レビュー P2）。
    Undetermined,
}

/// UTF-16 NUL 終端へ変換する。
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// シングルインスタンスの役割を判定する。第 1 インスタンスならパイプサーバーを生成して返す。
pub fn acquire(pipe_name: &str) -> InstanceRole {
    let wide = to_wide(pipe_name);
    // SAFETY: wide は NUL 終端の有効なワイド文字列。FIRST_PIPE_INSTANCE により、既存インスタンス
    // があればここで失敗する（＝自分は第 2 インスタンス）。
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            PIPE_UNLIMITED_INSTANCES,
            READ_CHUNK as u32,
            READ_CHUNK as u32,
            0,
            None,
        )
    };
    if !handle.is_invalid() {
        InstanceRole::Primary(PipeServer { handle })
    } else {
        // SAFETY: 直前の CreateNamedPipeW 失敗直後に呼ぶ。
        let err = unsafe { GetLastError() };
        if err == ERROR_ACCESS_DENIED || err == ERROR_PIPE_BUSY {
            // 既存インスタンスがパイプを保持している。
            InstanceRole::Secondary
        } else {
            // 予期しない失敗。既存インスタンスの有無を確定できないため Undetermined を返し、
            // 呼び出し側で単独通常起動へフォールバックさせる（要求を黙って失わない, #487 P2）。
            log::warn!("CreateNamedPipeW failed unexpectedly ({err:?}); cannot determine instance");
            InstanceRole::Undetermined
        }
    }
}

/// 第 1 インスタンスが保持するパイプサーバー。単一ハンドルで接続を直列処理する。
pub struct PipeServer {
    handle: HANDLE,
}

// SAFETY: HANDLE はカーネルオブジェクトへの参照で、生成スレッドと受信スレッドで同時使用しない
// （move して受信スレッドが専有する）ため、スレッド間の move は安全。
//
// 要求元: `main.rs` の `std::thread::spawn(move || ipc_server.serve(…))`——受信ループを
// 背景スレッドへ move する。`HANDLE` は `*mut c_void` を包むので自動では `Send` にならない。
// `Sync` は要らない（共有せず move するだけ）。許可リストは `tests/unsafe_send_sync_test.rs`。
unsafe impl Send for PipeServer {}

impl PipeServer {
    /// 1 接続を受け入れて 1 コマンドを読み取る（ブロッキング）。
    ///
    /// `ConnectNamedPipe` は通常クライアント接続までブロックするが、待つ前にクライアントが
    /// 接続まで済ませていた場合は即座にエラーで戻る:
    /// - `ERROR_PIPE_CONNECTED` — `ConnectNamedPipe` 呼出前に接続済み。
    /// - `ERROR_NO_DATA` — 接続後、サーバーが待つ前に書き込み + close まで完了済み。
    ///
    /// パイプは `acquire`（`main` 冒頭）で作成されるが受信ループ開始は `MainWindow::new` 後の
    /// ため、その間に第 2 プロセスが接続・書込・close を終えるとこの経路に入る。いずれの場合も
    /// バッファに未読データが残るため、成功扱いにして必ず読み取る（#487 レビュー P1: 起動直後の
    /// 要求を取りこぼさない）。それ以外のエラーは接続なしとみなし読み取りをスキップする。
    ///
    /// 戻り値は復元できたコマンド（未接続・パースエラー時は `None`）。
    pub fn accept_one(&self) -> Option<IpcCommand> {
        // SAFETY: self.handle は acquire() が生成した有効なパイプハンドル。
        let proceed = if unsafe { ConnectNamedPipe(self.handle, None) }.is_ok() {
            true
        } else {
            // SAFETY: 直前の ConnectNamedPipe 失敗直後に呼ぶ。
            let err = unsafe { GetLastError() };
            matches!(err, ERROR_PIPE_CONNECTED | ERROR_NO_DATA)
        };

        let cmd = if proceed {
            read_command(self.handle)
        } else {
            None
        };

        // SAFETY: 同上。次の接続受け入れのため切断する。失敗しても継続する。
        let _ = unsafe { DisconnectNamedPipe(self.handle) };
        cmd
    }

    /// 受信ループ（ブロッキング）。背景スレッドから呼ぶこと。接続ごとに 1 コマンドを読み取り、
    /// 復元できた [`IpcCommand`] を `on_command` へ渡す。ハンドルはプロセス終了まで解放しない。
    pub fn serve<F: FnMut(IpcCommand)>(&self, mut on_command: F) {
        loop {
            match self.accept_one() {
                Some(cmd) => on_command(cmd),
                // 未接続の予期しないエラーで即時ループしないよう短く待つ（通常は ConnectNamedPipe が
                // 接続までブロックするため空振りは稀）。
                None => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
    }
}

impl Drop for PipeServer {
    fn drop(&mut self) {
        // SAFETY: handle は acquire() 由来の有効ハンドル。
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// 接続済みパイプから EOF まで読み取り、JSON を [`IpcCommand`] に復元する。
fn read_command(handle: HANDLE) -> Option<IpcCommand> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; READ_CHUNK];
    loop {
        let mut read: u32 = 0;
        // SAFETY: handle は接続済みの有効なパイプ。chunk は有効なバッファ。
        let ok = unsafe { ReadFile(handle, Some(&mut chunk), Some(&mut read), None) };
        if ok.is_err() || read == 0 {
            // クライアントが書き込み後にハンドルを閉じると ERROR_BROKEN_PIPE で抜ける（＝EOF）。
            break;
        }
        buf.extend_from_slice(&chunk[..read as usize]);
    }
    if buf.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(&buf);
    match IpcCommand::deserialize(&text) {
        Ok(cmd) => Some(cmd),
        Err(e) => {
            log::warn!("Failed to parse IPC command: {e} (raw: {text:?})");
            None
        }
    }
}

/// 第 2 インスタンスから第 1 インスタンスへコマンドを送る。
///
/// パイプはクライアント側では通常のファイルとして扱えるため `std::fs` で開く。サーバー起動直後の
/// 一瞬の未生成 / ビジーを吸収するため、短い間隔で数回リトライする。
pub fn send_command(pipe_name: &str, cmd: &IpcCommand) -> Result<(), AppError> {
    let json = cmd
        .serialize()
        .map_err(|e| AppError::Unknown(format!("failed to serialize IPC command: {e}").into()))?;

    let mut last_err: Option<std::io::Error> = None;
    for attempt in 0..CLIENT_RETRIES {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe_name)
        {
            Ok(mut file) => {
                file.write_all(json.as_bytes())?;
                file.flush()?;
                // drop(file) で書き込み端が閉じ、サーバー側が EOF を検知して読み取りを完了する。
                return Ok(());
            }
            Err(e) => {
                last_err = Some(e);
                if attempt + 1 < CLIENT_RETRIES {
                    std::thread::sleep(CLIENT_RETRY_INTERVAL);
                }
            }
        }
    }
    Err(AppError::Io(last_err.unwrap_or_else(|| {
        std::io::Error::other("failed to connect to existing instance pipe")
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;

    /// テスト専用のユニークなパイプ名（プロセス ID + サフィックスで衝突回避）。
    fn test_pipe_name(suffix: &str) -> String {
        format!(r"\\.\pipe\nextfiler-test-{}-{suffix}", std::process::id())
    }

    /// 2 回目の `acquire` は Secondary になる（`FILE_FLAG_FIRST_PIPE_INSTANCE` の単一保持）。
    #[test]
    fn second_acquire_is_secondary() {
        let name = test_pipe_name("acq");
        let _primary = match acquire(&name) {
            InstanceRole::Primary(s) => s,
            other => panic!("expected Primary, got {:?}", role_label(&other)),
        };
        match acquire(&name) {
            InstanceRole::Secondary => {}
            other => panic!("expected Secondary, got {:?}", role_label(&other)),
        }
    }

    /// 起動時競合の再現: サーバーが `accept_one` を呼ぶ前にクライアントが接続・書込・close を
    /// 完了しても、バッファの未読データを取りこぼさず回収する（#487 レビュー P1）。
    #[test]
    fn accept_one_reads_command_written_before_wait() {
        let name = test_pipe_name("race");
        let server = match acquire(&name) {
            InstanceRole::Primary(s) => s,
            other => panic!("expected Primary, got {:?}", role_label(&other)),
        };
        let cmd = IpcCommand::ShowFolders(vec![PathBuf::from(r"C:\race\test")]);
        // accept_one 呼出前に送信を完走させる（send_command は書込後に close する）。
        send_command(&name, &cmd).expect("client send should succeed");
        let received = server.accept_one();
        assert_eq!(received, Some(cmd));
    }

    fn role_label(r: &InstanceRole) -> &'static str {
        match r {
            InstanceRole::Primary(_) => "Primary",
            InstanceRole::Secondary => "Secondary",
            InstanceRole::Undetermined => "Undetermined",
        }
    }

    /// パイプ名がユーザー修飾された正しい接頭辞を持つ。
    #[test]
    fn pipe_name_has_prefix() {
        let name = pipe_name();
        assert!(
            name.starts_with(r"\\.\pipe\nextfiler-"),
            "unexpected pipe name: {name}"
        );
        // 名前部分に不正文字（バックスラッシュ）が混入していない（接頭辞より後ろ）。
        let suffix = &name[r"\\.\pipe\nextfiler-".len()..];
        assert!(!suffix.contains('\\'), "suffix must be sanitized: {suffix}");
        assert!(!suffix.is_empty(), "suffix must not be empty");
    }
}
