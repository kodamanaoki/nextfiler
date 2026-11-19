//! Single-instance detection and IPC transport over a named pipe.
//!
//! # Single-instance decision (race-free)
//! At startup it tries [`CreateNamedPipeW`] with `FILE_FLAG_FIRST_PIPE_INSTANCE`. This flag makes
//! the creation fail unless it is the first instance of a pipe with that name, so the OS itself
//! guarantees that only the one process that came up first can hold the server, without also using
//! a named mutex.
//! - Creation succeeds → this process is the first instance ([`InstanceRole::Primary`]). It runs
//!   the receive loop.
//! - Creation fails (`ERROR_ACCESS_DENIED` / `ERROR_PIPE_BUSY`) → an instance already exists
//!   ([`InstanceRole::Secondary`]). It sends the command as a client and exits.
//!
//! # Transport
//! The second instance (client) opens the pipe with `std::fs`, writes the [`IpcCommand`] encoded as
//! JSON, and closes it. The first instance (server) handles 1 connection = 1 command, repeating
//! `ConnectNamedPipe` → read until EOF → `DisconnectNamedPipe` serially on a single handle. Since
//! the use is low-frequency, it does not create multiple instances; one pipe is enough.

use super::protocol::{IpcCommand, IpcHint};
use crate::domain::error::{AppError, ErrorDetail};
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

/// Chunk size of the pipe receive buffer (a command is about a dozen to a few hundred bytes).
const READ_CHUNK: usize = 4096;

/// Retry count and interval when a client connection fails (absorbs the brief window right after
/// the server starts in which the pipe is not yet created).
const CLIENT_RETRIES: u32 = 20;
const CLIENT_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

/// How long the command that follows a hint keeps waiting while the pipe is busy (#3055).
///
/// The server has a single pipe instance, and before its receive loop starts (the whole startup of
/// the first instance) one connection can be buffered, but the next one gets `ERROR_PIPE_BUSY`
/// until the first is read and disconnected. Without a hint the command is that one buffered
/// connection; after a hint it is the second, so it has to wait for the receive loop instead of
/// giving up after the ~1 second of [`CLIENT_RETRIES`]. A busy pipe means the first instance is
/// alive, so the wait is bounded generously; a vanished pipe still fails after the usual retries.
const HINTED_COMMAND_BUSY_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// One message read from a connection: a command, or a hint sent ahead of it (#3055).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Incoming {
    Command(IpcCommand),
    Hint(IpcHint),
}

/// Builds the pipe name for the current user (`\\.\pipe\nextfiler-<user>`).
///
/// The pipe namespace is machine-global, so the name is qualified with `USERNAME` to avoid
/// collisions when several users are logged in at once (RDP / fast user switching). Characters
/// that are invalid in a name are removed, and if the user name cannot be obtained it falls back
/// to a fixed name.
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

/// Which side of the single-instance arrangement this process is on.
pub enum InstanceRole {
    /// The first instance. It runs the receive loop on the server it holds.
    Primary(PipeServer),
    /// An instance already exists (`ERROR_ACCESS_DENIED` / `ERROR_PIPE_BUSY`). It sends the
    /// command as a client.
    Secondary,
    /// The pipe could not be created, but whether an instance already exists cannot be determined
    /// either (an unexpected `CreateNamedPipeW` error). So that the request is not swallowed, the
    /// caller falls back to a plain standalone startup (#487 review P2).
    Undetermined,
}

/// Converts to UTF-16 with a NUL terminator.
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Decides the single-instance role. If this is the first instance, it creates and returns the pipe
/// server.
pub fn acquire(pipe_name: &str) -> InstanceRole {
    let wide = to_wide(pipe_name);
    // SAFETY: wide is a valid NUL-terminated wide string. Because of FIRST_PIPE_INSTANCE, the call
    // fails here if an instance already exists (i.e. this process is the second instance).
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
        // SAFETY: called right after the CreateNamedPipeW failure.
        let err = unsafe { GetLastError() };
        if err == ERROR_ACCESS_DENIED || err == ERROR_PIPE_BUSY {
            // An existing instance holds the pipe.
            InstanceRole::Secondary
        } else {
            // An unexpected failure. Since whether an instance exists cannot be determined, return
            // Undetermined and let the caller fall back to a plain standalone startup (so the
            // request is not silently lost, #487 P2).
            log::warn!("CreateNamedPipeW failed unexpectedly ({err:?}); cannot determine instance");
            InstanceRole::Undetermined
        }
    }
}

/// The pipe server held by the first instance. It handles connections serially on a single handle.
pub struct PipeServer {
    handle: HANDLE,
}

// SAFETY: HANDLE is a reference to a kernel object, and the creating thread and the receiving
// thread never use it at the same time (it is moved and the receiving thread owns it exclusively),
// so moving it between threads is safe.
//
// Requested by: `std::thread::spawn(move || ipc_server.serve(…))` in `main.rs` — it moves the
// receive loop to a background thread. `HANDLE` wraps a `*mut c_void`, so it is not `Send`
// automatically. `Sync` is not needed (it is only moved, not shared). The allow list is in
// `tests/unsafe_send_sync_test.rs`.
unsafe impl Send for PipeServer {}

impl PipeServer {
    /// Accepts one connection and reads one command (blocking).
    ///
    /// `ConnectNamedPipe` normally blocks until a client connects, but if the client had already
    /// finished connecting before the wait began, it returns immediately with an error:
    /// - `ERROR_PIPE_CONNECTED` — connected before `ConnectNamedPipe` was called.
    /// - `ERROR_NO_DATA` — after connecting, the client had already finished writing and closing
    ///   before the server waited.
    ///
    /// The pipe is created by `acquire` (at the top of `main`), but the receive loop starts only
    /// after `MainWindow::new`, so if a second process finishes connecting, writing, and closing in
    /// between, it takes this path. In either case unread data remains in the buffer, so it is
    /// treated as success and always read (#487 review P1: do not miss a request made right after
    /// startup). Any other error is regarded as no connection and the read is skipped.
    ///
    /// The return value is the restored message, a command or a hint (`None` when there was no
    /// connection or a parse error).
    pub(crate) fn accept_one(&self) -> Option<Incoming> {
        // SAFETY: self.handle is a valid pipe handle created by acquire().
        let proceed = if unsafe { ConnectNamedPipe(self.handle, None) }.is_ok() {
            true
        } else {
            // SAFETY: called right after the ConnectNamedPipe failure.
            let err = unsafe { GetLastError() };
            matches!(err, ERROR_PIPE_CONNECTED | ERROR_NO_DATA)
        };

        let cmd = if proceed {
            read_command(self.handle)
        } else {
            None
        };

        // SAFETY: same as above. Disconnects so the next connection can be accepted. It continues
        // even if this fails.
        let _ = unsafe { DisconnectNamedPipe(self.handle) };
        cmd
    }

    /// The receive loop (blocking). Call it from a background thread. It reads one command per
    /// connection and passes the restored [`IpcCommand`] to `on_command`. A hint
    /// ([`IpcHint::UnreachableHosts`], #3055) seeds the reachability cache instead and does not
    /// reach `on_command`. The handle is not released until the process exits.
    pub fn serve<F: FnMut(IpcCommand)>(&self, mut on_command: F) {
        loop {
            match self.accept_one() {
                Some(Incoming::Command(cmd)) => on_command(cmd),
                Some(Incoming::Hint(hint)) => apply_hint(
                    &hint,
                    crate::infrastructure::network_reachability::note_unreachable,
                ),
                // Wait briefly so an unexpected not-connected error does not spin the loop at once
                // (normally ConnectNamedPipe blocks until a connection, so an idle pass is rare).
                None => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
    }
}

impl Drop for PipeServer {
    fn drop(&mut self) {
        // SAFETY: handle is a valid handle that came from acquire().
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// Applies a received hint: each unreachable host goes to `note_unreachable` (production:
/// [`crate::infrastructure::network_reachability::note_unreachable`]), so the enumeration of the
/// command that follows fails without probing the host again (#3055).
fn apply_hint(hint: &IpcHint, mut note_unreachable: impl FnMut(&str)) {
    match hint {
        IpcHint::UnreachableHosts(hosts) => {
            log::info!("IPC hint: unreachable hosts {hosts:?}");
            for host in hosts {
                note_unreachable(host);
            }
        }
    }
}

/// Reads from a connected pipe until EOF and restores the JSON into an [`Incoming`]. It is parsed
/// as an [`IpcCommand`] first, then as an [`IpcHint`].
fn read_command(handle: HANDLE) -> Option<Incoming> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; READ_CHUNK];
    loop {
        let mut read: u32 = 0;
        // SAFETY: handle is a valid connected pipe. chunk is a valid buffer.
        let ok = unsafe { ReadFile(handle, Some(&mut chunk), Some(&mut read), None) };
        if ok.is_err() || read == 0 {
            // When the client closes the handle after writing, the loop exits on ERROR_BROKEN_PIPE
            // (i.e. EOF).
            break;
        }
        buf.extend_from_slice(&chunk[..read as usize]);
    }
    if buf.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(&buf);
    match IpcCommand::deserialize(&text) {
        Ok(cmd) => Some(Incoming::Command(cmd)),
        Err(e) => match IpcHint::deserialize(&text) {
            Ok(hint) => Some(Incoming::Hint(hint)),
            Err(_) => {
                log::warn!("Failed to parse IPC command: {e} (raw: {text:?})");
                None
            }
        },
    }
}

/// Sends a command from the second instance to the first instance.
///
/// On the client side the pipe can be treated as an ordinary file, so it is opened with `std::fs`.
/// To absorb the brief not-yet-created / busy window right after the server starts, it retries a
/// few times at a short interval.
pub fn send_command(pipe_name: &str, cmd: &IpcCommand) -> Result<(), AppError> {
    let json = cmd.serialize().map_err(|e| {
        AppError::Unknown(ErrorDetail::with_diagnostic(
            "error-detail-unexpected-state",
            format!("IPC command: {e}"),
        ))
    })?;
    send_json(pipe_name, &json, std::time::Duration::ZERO)
}

/// Sends the command that follows a successful [`send_hint`] (#3055). The hint may occupy the
/// server's single pipe instance until its receive loop starts, so a busy pipe is waited for up to
/// [`HINTED_COMMAND_BUSY_WAIT`] instead of failing after the usual retries.
pub fn send_command_after_hint(pipe_name: &str, cmd: &IpcCommand) -> Result<(), AppError> {
    let json = cmd.serialize().map_err(|e| {
        AppError::Unknown(ErrorDetail::with_diagnostic(
            "error-detail-unexpected-state",
            format!("IPC command: {e}"),
        ))
    })?;
    send_json(pipe_name, &json, HINTED_COMMAND_BUSY_WAIT)
}

/// Sends a hint ahead of the command from the second instance to the first instance (#3055). It
/// is a separate pipe connection, so [`IpcCommand`]'s wire shape stays unchanged.
pub fn send_hint(pipe_name: &str, hint: &IpcHint) -> Result<(), AppError> {
    let json = hint.serialize().map_err(|e| {
        AppError::Unknown(ErrorDetail::with_diagnostic(
            "error-detail-unexpected-state",
            format!("IPC hint: {e}"),
        ))
    })?;
    send_json(pipe_name, &json, std::time::Duration::ZERO)
}

/// Writes one JSON message over one pipe connection, retrying while the pipe is not yet available.
///
/// Every failure counts toward [`CLIENT_RETRIES`], except `ERROR_PIPE_BUSY` while `busy_wait` has
/// not elapsed since the first attempt (the pipe exists and its server is alive, only the single
/// instance is taken).
fn send_json(pipe_name: &str, json: &str, busy_wait: std::time::Duration) -> Result<(), AppError> {
    let start = std::time::Instant::now();
    let mut failures = 0u32;
    loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe_name)
        {
            Ok(mut file) => {
                file.write_all(json.as_bytes())?;
                file.flush()?;
                // drop(file) closes the write end, and the server side detects EOF and completes
                // the read.
                return Ok(());
            }
            Err(e) => {
                let busy = e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32);
                if !(busy && start.elapsed() < busy_wait) {
                    failures += 1;
                    if failures >= CLIENT_RETRIES {
                        return Err(AppError::Io(e));
                    }
                }
                std::thread::sleep(CLIENT_RETRY_INTERVAL);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;

    /// A unique pipe name for tests only (the process ID + a suffix avoids collisions).
    fn test_pipe_name(suffix: &str) -> String {
        format!(r"\\.\pipe\nextfiler-test-{}-{suffix}", std::process::id())
    }

    /// The second `acquire` becomes Secondary (`FILE_FLAG_FIRST_PIPE_INSTANCE` allows a single
    /// holder).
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

    /// Reproduces the startup race: even if the client finishes connecting, writing, and closing
    /// before the server calls `accept_one`, the unread data in the buffer is collected without
    /// being missed (#487 review P1).
    #[test]
    fn accept_one_reads_command_written_before_wait() {
        let name = test_pipe_name("race");
        let server = match acquire(&name) {
            InstanceRole::Primary(s) => s,
            other => panic!("expected Primary, got {:?}", role_label(&other)),
        };
        let cmd = IpcCommand::ShowFolders(vec![PathBuf::from(r"C:\race\test")]);
        // Let the send run to completion before accept_one is called (send_command closes after
        // writing).
        send_command(&name, &cmd).expect("client send should succeed");
        let received = server.accept_one();
        assert_eq!(received, Some(Incoming::Command(cmd)));
    }

    /// A hint sent before a command arrives first as a hint, then the command (#3055).
    #[test]
    fn hint_then_command_are_received_in_order() {
        let name = test_pipe_name("hint");
        let server = match acquire(&name) {
            InstanceRole::Primary(s) => s,
            other => panic!("expected Primary, got {:?}", role_label(&other)),
        };
        let hint = IpcHint::UnreachableHosts(vec!["srv".to_string()]);
        let cmd = IpcCommand::ShowFolders(vec![PathBuf::from(r"\\srv\share")]);
        send_hint(&name, &hint).expect("hint send should succeed");
        assert_eq!(server.accept_one(), Some(Incoming::Hint(hint)));
        // After the first connection is disconnected the pipe is busy until the server waits
        // again, so the second send retries on a thread while `accept_one` waits.
        let sender = {
            let (name, cmd) = (name.clone(), cmd.clone());
            std::thread::spawn(move || send_command(&name, &cmd))
        };
        assert_eq!(server.accept_one(), Some(Incoming::Command(cmd)));
        sender
            .join()
            .expect("sender thread")
            .expect("command send should succeed");
    }

    /// The startup race with a hint (#3055): the hint is buffered in the single pipe instance
    /// before the receive loop starts, and the command that follows must still arrive when the
    /// loop starts later than the ~1 second of the usual retries.
    #[test]
    fn command_after_hint_waits_for_a_late_receive_loop() {
        let name = test_pipe_name("late");
        let server = match acquire(&name) {
            InstanceRole::Primary(s) => s,
            other => panic!("expected Primary, got {:?}", role_label(&other)),
        };
        let hint = IpcHint::UnreachableHosts(vec!["srv".to_string()]);
        let cmd = IpcCommand::ShowFolders(vec![PathBuf::from(r"\\srv\share")]);
        let sender = {
            let (name, hint, cmd) = (name.clone(), hint.clone(), cmd.clone());
            std::thread::spawn(move || {
                send_hint(&name, &hint)?;
                send_command_after_hint(&name, &cmd)
            })
        };
        // Longer than CLIENT_RETRIES * CLIENT_RETRY_INTERVAL: the plain retries would give up.
        std::thread::sleep(CLIENT_RETRY_INTERVAL * (CLIENT_RETRIES + 10));
        // A sender that already gave up would leave the second `accept_one` waiting forever, so
        // the failure is reported here instead of hanging the test.
        if sender.is_finished() {
            panic!(
                "the sender finished before the receive loop started: {:?}",
                sender.join().expect("sender thread")
            );
        }
        assert_eq!(server.accept_one(), Some(Incoming::Hint(hint)));
        assert_eq!(server.accept_one(), Some(Incoming::Command(cmd)));
        sender
            .join()
            .expect("sender thread")
            .expect("the command after the hint should be delivered");
    }

    /// A hint seeds every host it carries (#3055).
    #[test]
    fn apply_hint_notes_every_host() {
        let mut noted = Vec::new();
        apply_hint(
            &IpcHint::UnreachableHosts(vec!["a".to_string(), "b".to_string()]),
            |h| noted.push(h.to_string()),
        );
        assert_eq!(noted, vec!["a".to_string(), "b".to_string()]);
    }

    fn role_label(r: &InstanceRole) -> &'static str {
        match r {
            InstanceRole::Primary(_) => "Primary",
            InstanceRole::Secondary => "Secondary",
            InstanceRole::Undetermined => "Undetermined",
        }
    }

    /// The pipe name has the correct user-qualified prefix.
    #[test]
    fn pipe_name_has_prefix() {
        let name = pipe_name();
        assert!(
            name.starts_with(r"\\.\pipe\nextfiler-"),
            "unexpected pipe name: {name}"
        );
        // No invalid character (backslash) has slipped into the name part (after the prefix).
        let suffix = &name[r"\\.\pipe\nextfiler-".len()..];
        assert!(!suffix.contains('\\'), "suffix must be sanitized: {suffix}");
        assert!(!suffix.is_empty(), "suffix must not be empty");
    }
}
