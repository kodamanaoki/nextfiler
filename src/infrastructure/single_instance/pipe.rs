//! Single-instance detection and IPC transport over a named pipe.
//!
//! # Single-instance decision (race-free)
//! At startup it tries [`CreateNamedPipeW`] with `FILE_FLAG_FIRST_PIPE_INSTANCE`. This flag makes
//! the creation fail unless it is the first instance of a pipe with that name, so the OS itself
//! guarantees that only the one process that came up first can hold the server, without also using
//! a named mutex.
//! - Creation succeeds → this process is the first instance ([`InstanceRole::Primary`]). It runs
//!   the receive loop.
//! - Creation fails (`ERROR_ACCESS_DENIED` / `ERROR_PIPE_BUSY`) → a pipe of that name already
//!   exists ([`InstanceRole::Secondary`]). It tries to hand over its command as a client.
//!
//! # Trust (#3221)
//! The pipe namespace is machine-global and any account may create any name, so "the name exists"
//! does not mean "my instance exists".
//! - The name carries the user SID and the session id, the pipe is owned by the user and grants
//!   only the user, and remote clients are rejected.
//! - The client reads the **owner of the pipe it opened** before writing anything. Another ordinary
//!   account cannot make the user the owner of its pipe. When the owner cannot be confirmed
//!   ([`SendError::Unverified`]) nothing is sent and the launch starts standalone.
//! - The server reads at most [`MAX_MESSAGE`] bytes within [`READ_TIMEOUT`] per connection.
//!
//! # Transport
//! The second instance (client) opens the pipe with `std::fs`, writes the [`IpcCommand`] encoded as
//! JSON, and closes it. The first instance (server) handles 1 connection = 1 command, repeating
//! `ConnectNamedPipe` → read until EOF → `DisconnectNamedPipe` serially on a single handle. Since
//! the use is low-frequency, it does not create multiple instances; one pipe is enough.

use super::protocol::{IpcCommand, IpcHint};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::user_sid::{current_session_id, current_user_sid, sid_to_string};
use std::fs::File;
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, ERROR_SUCCESS, GetLastError, HANDLE, HLOCAL, LocalFree, WAIT_OBJECT_0,
    WIN32_ERROR,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile,
    SECURITY_IDENTIFICATION,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::{Owned, PCWSTR};

/// Chunk size of the pipe receive buffer (a command is about a dozen to a few hundred bytes).
const READ_CHUNK: usize = 4096;

/// Largest message accepted from one connection. An ordinary command is far smaller: a command line
/// holds at most 32767 characters, and only thousands of relative arguments, each made absolute,
/// could come near this.
const MAX_MESSAGE: usize = 1024 * 1024;

/// How long one connection may take in total, from being accepted to EOF. A client writes its
/// message at once, so this only bounds a client that holds the connection open.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Retry count and interval when a client connection fails (absorbs the brief window right after
/// the server starts in which the pipe is not yet created).
const CLIENT_RETRIES: u32 = 20;
const CLIENT_RETRY_INTERVAL: Duration = Duration::from_millis(50);

/// How long a client waits while the pipe is busy.
///
/// The server has a single pipe instance, and before its receive loop starts (the whole startup of
/// the first instance) one connection can be buffered, but the next one gets `ERROR_PIPE_BUSY`
/// until the first is read and disconnected. Once the loop runs, [`READ_TIMEOUT`] bounds each
/// connection. A squatter can keep its own pipe busy forever, so the launch does not wait on it for
/// good; a first instance that takes longer to start costs a second process.
const BUSY_WAIT: Duration = Duration::from_secs(10);

/// How long the command that follows a hint keeps waiting while the pipe is busy (#3055). The hint
/// itself is then the one buffered connection, so the command has to wait for the receive loop.
const HINTED_COMMAND_BUSY_WAIT: Duration = Duration::from_secs(30);

/// One message read from a connection: a command, or a hint sent ahead of it (#3055).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Incoming {
    Command(IpcCommand),
    Hint(IpcHint),
}

/// Builds the pipe name for the current user and session
/// (`\\.\pipe\nextfiler-<SID>-<session id>`). `None` if either cannot be looked up.
///
/// The pipe namespace is machine-global, so the name is qualified to avoid collisions when several
/// users are logged in at once (RDP / fast user switching). The SID is unique across accounts of
/// the same name (`bob` and `CORP\bob`), and the session id keeps a launch from being handed to a
/// window in a session the user is not looking at.
///
/// A launch on an overridden per-user data folder (#3418) appends that folder's identifier, so it
/// runs beside the default instance and beside launches on other folders, while launches on the
/// same folder still meet in one instance. The default launch keeps the name it always had.
pub fn pipe_name() -> Option<String> {
    Some(format_pipe_name(
        current_user_sid()?,
        current_session_id()?,
        crate::infrastructure::app_paths::user_data_instance_id(),
    ))
}

fn format_pipe_name(sid: &str, session: u32, folder_id: Option<&str>) -> String {
    match folder_id {
        None => format!(r"\\.\pipe\nextfiler-{sid}-{session}"),
        Some(id) => format!(r"\\.\pipe\nextfiler-{sid}-{session}-{id}"),
    }
}

/// Which side of the single-instance arrangement this process is on.
enum InstanceRole {
    /// The first instance. It runs the receive loop on the server it holds.
    Primary(PipeServer),
    /// A pipe of that name already exists (`ERROR_ACCESS_DENIED` / `ERROR_PIPE_BUSY`). Whether it
    /// is this user's instance is confirmed when connecting as a client (#3221).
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

/// A security descriptor allocated by Win32 and freed on drop.
struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

impl SecurityDescriptor {
    /// Owned by `sid` and granting access only to `sid`. The owner is set explicitly because an
    /// elevated process would otherwise leave it to the Administrators group, and the client
    /// compares it with the user.
    fn only(sid: &str) -> windows::core::Result<Self> {
        Self::parse(&format!("O:{sid}D:P(A;;GA;;;{sid})"))
    }

    fn parse(sddl: &str) -> windows::core::Result<Self> {
        let sddl = to_wide(sddl);
        let mut psd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is NUL-terminated and lives during the call. `psd` is allocated only on
        // success and is freed by `Drop`.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut psd,
                None,
            )
        }?;
        Ok(Self(psd))
    }

    /// Attributes that point at this descriptor, valid while it lives.
    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by Win32 with `LocalAlloc`, and freed only here.
        let _ = unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

/// Decides the single-instance role. If this is the first instance, it creates and returns the pipe
/// server.
fn acquire(pipe_name: &str) -> InstanceRole {
    let Some(sid) = current_user_sid() else {
        log::warn!("The user SID is unavailable; cannot determine instance");
        return InstanceRole::Undetermined;
    };
    // SAFETY: creates an unnamed manual-reset event, owned by the returned value.
    let event = unsafe { CreateEventW(None, true, false, None).map(|h| Owned::new(h)) };
    let (descriptor, event) = match (SecurityDescriptor::only(sid), event) {
        (Ok(descriptor), Ok(event)) => (descriptor, event),
        (Err(e), _) | (_, Err(e)) => {
            log::warn!("Could not prepare the pipe ({e}); cannot determine instance");
            return InstanceRole::Undetermined;
        }
    };
    let attributes = descriptor.attributes();
    let wide = to_wide(pipe_name);
    // SAFETY: wide is a valid NUL-terminated wide string, and attributes / descriptor live during
    // the call. Because of FIRST_PIPE_INSTANCE, the call fails here if an instance already exists
    // (i.e. this process is the second instance).
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            READ_CHUNK as u32,
            READ_CHUNK as u32,
            0,
            Some(&attributes),
        )
    };
    if !handle.is_invalid() {
        InstanceRole::Primary(PipeServer {
            // SAFETY: the handle was just created and is owned only by this value.
            handle: unsafe { Owned::new(handle) },
            event,
            read_timeout: READ_TIMEOUT,
        })
    } else {
        // SAFETY: called right after the CreateNamedPipeW failure.
        let err = unsafe { GetLastError() };
        if err == ERROR_ACCESS_DENIED || err == ERROR_PIPE_BUSY {
            // A pipe of that name exists.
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
    handle: Owned<HANDLE>,
    /// Signalled when an overlapped operation on `handle` completes (one is pending at a time).
    event: Owned<HANDLE>,
    /// [`READ_TIMEOUT`], shortened by tests.
    read_timeout: Duration,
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
        let connected = self.overlapped(None, |ov| {
            // SAFETY: self.handle is a valid pipe handle created by acquire(), and `ov` outlives
            // the operation (`overlapped` waits for its end).
            unsafe { ConnectNamedPipe(*self.handle, Some(ov)) }
        });
        let proceed = match connected {
            Ok(_) => true,
            Err(err) => matches!(err, ERROR_PIPE_CONNECTED | ERROR_NO_DATA),
        };

        let cmd = if proceed { self.read_message() } else { None };

        // SAFETY: same as above. Disconnects so the next connection can be accepted. It continues
        // even if this fails.
        let _ = unsafe { DisconnectNamedPipe(*self.handle) };
        cmd
    }

    /// Issues one overlapped operation and waits for its end, cancelling it after `timeout`
    /// (`None` = no limit). Returns the number of bytes transferred. A cancelled operation ends in
    /// `ERROR_OPERATION_ABORTED`; one that completed while being cancelled counts as completed.
    fn overlapped(
        &self,
        timeout: Option<Duration>,
        issue: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
    ) -> Result<u32, WIN32_ERROR> {
        let mut ov = OVERLAPPED {
            hEvent: *self.event,
            ..Default::default()
        };
        if let Err(e) = issue(&mut ov) {
            let err = WIN32_ERROR::from_error(&e).unwrap_or(ERROR_OPERATION_ABORTED);
            if err != ERROR_IO_PENDING {
                return Err(err);
            }
            let ms = timeout.map_or(INFINITE, |t| t.as_millis().min(INFINITE as u128 - 1) as u32);
            // SAFETY: both handles are valid. `ov` is still alive, and the operation is the only
            // one pending on the handle.
            unsafe {
                if WaitForSingleObject(*self.event, ms) != WAIT_OBJECT_0 {
                    let _ = CancelIoEx(*self.handle, Some(&ov));
                }
            }
        }
        let mut bytes = 0u32;
        // SAFETY: as above. It waits until the operation has really ended, so neither `ov` nor the
        // caller's buffer is released while the kernel can still write to it.
        unsafe { GetOverlappedResult(*self.handle, &ov, &mut bytes, true) }
            .map_err(|e| WIN32_ERROR::from_error(&e).unwrap_or(ERROR_OPERATION_ABORTED))?;
        Ok(bytes)
    }

    /// Reads from the connected pipe until EOF and restores the message. A message that does not
    /// end within the read timeout, or is larger than [`MAX_MESSAGE`], is dropped as a whole
    /// (#3221).
    fn read_message(&self) -> Option<Incoming> {
        let start = Instant::now();
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; READ_CHUNK];
        loop {
            // Data already in the pipe is read even when nothing is left of the time (it is bounded
            // by MAX_MESSAGE); only waiting is bounded by the time.
            let left = self.read_timeout.saturating_sub(start.elapsed());
            let result = self.overlapped(Some(left), |ov| {
                // SAFETY: the pipe is valid, and `chunk` and `ov` outlive the operation.
                unsafe { ReadFile(*self.handle, Some(&mut chunk), None, Some(ov)) }
            });
            match result {
                Ok(read) if read > 0 => {
                    if buf.len() + read as usize > MAX_MESSAGE {
                        log::warn!("IPC message dropped: larger than {MAX_MESSAGE} bytes");
                        return None;
                    }
                    buf.extend_from_slice(&chunk[..read as usize]);
                }
                Err(ERROR_OPERATION_ABORTED) => {
                    log::warn!("IPC message dropped: the client held the connection open");
                    return None;
                }
                // When the client closes the handle after writing, the loop exits on
                // ERROR_BROKEN_PIPE (i.e. EOF).
                _ => break,
            }
        }
        parse_message(&buf)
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

/// Restores the JSON into an [`Incoming`]. It is parsed as an [`IpcCommand`] first, then as an
/// [`IpcHint`].
fn parse_message(buf: &[u8]) -> Option<Incoming> {
    if buf.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(buf);
    match IpcCommand::deserialize(&text) {
        Ok(cmd) => Some(Incoming::Command(cmd)),
        Err(e) => match IpcHint::deserialize(&text) {
            Ok(hint) => Some(Incoming::Hint(hint)),
            Err(_) => {
                log::warn!("Failed to parse IPC command: {e} ({} bytes)", buf.len());
                None
            }
        },
    }
}

/// Why a message did not reach the first instance.
#[derive(Debug)]
enum SendError {
    /// The pipe is not confirmed as this user's own (owned by another account, refused, or gone).
    /// Nothing was sent to it (#3221).
    Unverified(String),
    /// The pipe stayed busy, so its owner could not be read. Treated as `Unverified` unless the
    /// instance was confirmed just before.
    Busy(std::io::Error),
    /// The first instance is confirmed, but the message could not be handed over.
    Failed(AppError),
}

/// What this launch does after the single-instance decision.
pub enum Launch {
    /// Start. With a server this is the first instance; without one it is standalone, because no
    /// instance of this user is confirmed (undetermined, or the pipe is not confirmed as ours).
    Start(Option<PipeServer>),
    /// The running instance took over (or, with nothing to hand over, is confirmed). Exit.
    Exit,
    /// The running instance is confirmed but could not be reached. A second one is not started
    /// (the single-instance guarantee, #487); report the failure and exit.
    ExitWithError(AppError),
}

/// Decides what this launch does. `pipe_name` is [`pipe_name`]; for `command` and
/// `unreachable_hosts`, see [`PipeClient::forward`].
pub fn settle(
    pipe_name: Option<&str>,
    command: Option<&IpcCommand>,
    unreachable_hosts: &[String],
) -> Launch {
    let Some(pipe_name) = pipe_name else {
        log::warn!("The pipe name is unavailable; starting standalone");
        return Launch::Start(None);
    };
    match acquire(pipe_name) {
        InstanceRole::Primary(server) => Launch::Start(Some(server)),
        // So that the request is not silently lost (#487 P2).
        InstanceRole::Undetermined => Launch::Start(None),
        InstanceRole::Secondary => {
            let sent = PipeClient::new(pipe_name)
                .and_then(|client| client.forward(command, unreachable_hosts));
            match sent {
                Ok(()) => Launch::Exit,
                Err(e) => {
                    let reason = match e {
                        SendError::Failed(e) => return Launch::ExitWithError(e),
                        SendError::Unverified(reason) => reason,
                        SendError::Busy(e) => e.to_string(),
                    };
                    log::warn!("Pipe not confirmed as ours ({reason}); starting here");
                    // The pipe may be gone by now (the first instance was exiting), so take the
                    // name if it is free; a standalone process would leave it to a later launch.
                    match acquire(pipe_name) {
                        InstanceRole::Primary(server) => Launch::Start(Some(server)),
                        _ => Launch::Start(None),
                    }
                }
            }
        }
    }
}

/// The client side: one pipe name and the SID that has to own it.
struct PipeClient<'a> {
    pipe_name: &'a str,
    owner_sid: &'a str,
    /// [`BUSY_WAIT`] and [`HINTED_COMMAND_BUSY_WAIT`], shortened by tests.
    busy_wait: Duration,
    hinted_busy_wait: Duration,
}

impl<'a> PipeClient<'a> {
    fn new(pipe_name: &'a str) -> Result<Self, SendError> {
        let owner_sid = current_user_sid()
            .ok_or_else(|| SendError::Unverified("the user SID is unavailable".to_string()))?;
        Ok(Self {
            pipe_name,
            owner_sid,
            busy_wait: BUSY_WAIT,
            hinted_busy_wait: HINTED_COMMAND_BUSY_WAIT,
        })
    }

    /// Hands a launch over to the instance that holds the pipe.
    ///
    /// - `None`: there is nothing to hand over (a launch with only `--tray`), so it only confirms
    ///   that the pipe is this user's instance.
    /// - `Some`: sends the command. The hosts this process already found unreachable go first, so
    ///   the first instance does not spend the probe budget again (#3055); a failure of that hint
    ///   only costs the duplicate probe, unless the pipe turned out not to be ours.
    fn forward(
        &self,
        command: Option<&IpcCommand>,
        unreachable_hosts: &[String],
    ) -> Result<(), SendError> {
        let Some(command) = command else {
            return self.connect(self.busy_wait).map(drop);
        };
        let mut hinted = false;
        if !unreachable_hosts.is_empty() {
            match self.send_hint(&IpcHint::UnreachableHosts(unreachable_hosts.to_vec())) {
                Ok(()) => hinted = true,
                Err(SendError::Failed(e)) => {
                    log::warn!("Failed to send the unreachable-host hint: {e}");
                }
                Err(e) => return Err(e),
            }
        }
        if !hinted {
            return self.send_command(command, self.busy_wait);
        }
        match self.send_command(command, self.hinted_busy_wait) {
            // The hint confirmed the instance just now, and the hint itself is what keeps it busy.
            Err(SendError::Busy(e)) => Err(SendError::Failed(AppError::Io(e))),
            sent => sent,
        }
    }

    /// Sends a command. `busy_wait` bounds the wait for a busy pipe.
    fn send_command(&self, cmd: &IpcCommand, busy_wait: Duration) -> Result<(), SendError> {
        self.send_json(cmd.serialize(), busy_wait)
    }

    /// Sends a hint ahead of the command (#3055). It is a separate pipe connection, so
    /// [`IpcCommand`]'s wire shape stays unchanged.
    fn send_hint(&self, hint: &IpcHint) -> Result<(), SendError> {
        self.send_json(hint.serialize(), self.busy_wait)
    }

    /// Writes one JSON message over one pipe connection.
    fn send_json(
        &self,
        json: Result<String, serde_json::Error>,
        busy_wait: Duration,
    ) -> Result<(), SendError> {
        let json = json.map_err(|e| {
            SendError::Failed(AppError::Unknown(ErrorDetail::with_diagnostic(
                "error-detail-unexpected-state",
                format!("IPC message: {e}"),
            )))
        })?;
        let mut file = self.connect(busy_wait)?;
        // The receiver would drop it as a whole, possibly after the last byte was accepted by the
        // pipe, so the loss would look like a success here.
        if json.len() > MAX_MESSAGE {
            return Err(SendError::Failed(AppError::Unknown(
                ErrorDetail::with_diagnostic(
                    "error-detail-unexpected-state",
                    format!("IPC message of {} bytes is over {MAX_MESSAGE}", json.len()),
                ),
            )));
        }
        // drop(file) closes the write end, and the server side detects EOF and completes the read.
        file.write_all(json.as_bytes())
            .and_then(|()| file.flush())
            .map_err(|e| SendError::Failed(AppError::Io(e)))
    }

    /// Opens the pipe and confirms that its owner is the user. Nothing may be written to a pipe
    /// that did not come from here.
    ///
    /// On the client side the pipe can be treated as an ordinary file, so it is opened with
    /// `std::fs`; a squatter gets identification level only. `ERROR_PIPE_BUSY` is waited for up to
    /// `busy_wait`, a refusal or a foreign owner ends at once, and every other failure is retried
    /// [`CLIENT_RETRIES`] times.
    fn connect(&self, busy_wait: Duration) -> Result<File, SendError> {
        let start = Instant::now();
        let mut failures = 0u32;
        loop {
            let opened = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .security_qos_flags(SECURITY_IDENTIFICATION.0)
                .open(self.pipe_name);
            let error = match opened {
                Ok(file) => {
                    return match pipe_owner(&file) {
                        Some(owner) if owner == self.owner_sid => Ok(file),
                        owner => Err(SendError::Unverified(format!(
                            "the pipe is owned by {}",
                            owner.as_deref().unwrap_or("an unreadable account")
                        ))),
                    };
                }
                Err(e) => e,
            };
            let give_up = match error.raw_os_error().map(|c| WIN32_ERROR(c as u32)) {
                Some(ERROR_PIPE_BUSY) => {
                    if start.elapsed() >= busy_wait {
                        return Err(SendError::Busy(error));
                    }
                    false
                }
                Some(ERROR_ACCESS_DENIED) => true,
                _ => {
                    failures += 1;
                    failures >= CLIENT_RETRIES
                }
            };
            if give_up {
                return Err(SendError::Unverified(format!(
                    "the pipe could not be opened: {error}"
                )));
            }
            std::thread::sleep(CLIENT_RETRY_INTERVAL);
        }
    }
}

/// The SID string of the owner of an open pipe. `None` if it cannot be read.
fn pipe_owner(file: &File) -> Option<String> {
    let mut owner = PSID::default();
    let mut psd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the handle is open during the call (read access carries `READ_CONTROL`). `psd` is
    // allocated only on success and freed by `SecurityDescriptor`; `owner` points inside it.
    unsafe {
        let status = GetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut psd),
        );
        if status != ERROR_SUCCESS {
            return None;
        }
        let _psd = SecurityDescriptor(psd);
        sid_to_string(owner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;
    use windows::Win32::System::Pipes::PeekNamedPipe;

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
        own(&name)
            .send_command(&cmd, BUSY_WAIT)
            .expect("client send should succeed");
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
        own(&name)
            .send_hint(&hint)
            .expect("hint send should succeed");
        assert_eq!(server.accept_one(), Some(Incoming::Hint(hint)));
        // After the first connection is disconnected the pipe is busy until the server waits
        // again, so the second send retries on a thread while `accept_one` waits.
        let sender = {
            let (name, cmd) = (name.clone(), cmd.clone());
            std::thread::spawn(move || own(&name).send_command(&cmd, BUSY_WAIT))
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
            let (name, cmd) = (name.clone(), cmd.clone());
            std::thread::spawn(move || own(&name).forward(Some(&cmd), &["srv".to_string()]))
        };
        // Longer than CLIENT_RETRIES * CLIENT_RETRY_INTERVAL: the retries alone would give up.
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

    /// The pipe name carries both the SID and the session id, so accounts of the same name and
    /// sessions of the same account do not share it (#3221).
    #[test]
    fn pipe_name_is_qualified_by_sid_and_session() {
        assert_eq!(
            format_pipe_name("S-1-5-21-7", 3, None),
            r"\\.\pipe\nextfiler-S-1-5-21-7-3"
        );
        let expected = format_pipe_name(
            current_user_sid().expect("SID"),
            current_session_id().expect("session"),
            crate::infrastructure::app_paths::user_data_instance_id(),
        );
        assert_eq!(pipe_name(), Some(expected));
    }

    /// Without an overridden data folder the pipe name is the one every build used before #3418,
    /// so a default launch still meets an older build's instance.
    #[test]
    fn pipe_name_is_unchanged_without_an_override() {
        assert_eq!(
            format_pipe_name("S-1-5-21-7", 3, None),
            r"\\.\pipe\nextfiler-S-1-5-21-7-3"
        );
    }

    /// An overridden data folder appends its identifier, so launches on different folders do not
    /// forward to each other (#3418).
    #[test]
    fn pipe_name_carries_the_folder_id_when_overridden() {
        assert_eq!(
            format_pipe_name("S-1-5-21-7", 3, Some("0123456789abcdef")),
            r"\\.\pipe\nextfiler-S-1-5-21-7-3-0123456789abcdef"
        );
        assert_ne!(
            format_pipe_name("S-1-5-21-7", 3, Some("0123456789abcdef")),
            format_pipe_name("S-1-5-21-7", 3, Some("fedcba9876543210"))
        );
    }

    fn own(name: &str) -> PipeClient<'_> {
        PipeClient::new(name).expect("the SID can be looked up")
    }

    fn primary(name: &str) -> PipeServer {
        match acquire(name) {
            InstanceRole::Primary(s) => s,
            other => panic!("expected Primary, got {:?}", role_label(&other)),
        }
    }

    fn raw_client(name: &str) -> File {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name)
            .expect("raw client")
    }

    #[track_caller]
    fn assert_unverified<T: std::fmt::Debug>(result: Result<T, SendError>) {
        assert!(
            matches!(result, Err(SendError::Unverified(_))),
            "expected Unverified, got {result:?}"
        );
    }

    /// The pipe is owned by the user, and its DACL grants the user and nobody else (#3221).
    #[test]
    fn pipe_security_grants_only_the_current_user() {
        use windows::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
        use windows::Win32::Security::DACL_SECURITY_INFORMATION;
        use windows::core::PWSTR;
        let name = test_pipe_name("sd");
        let server = primary(&name);
        let info = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        let to_sddl = |psd: &SecurityDescriptor| {
            let mut raw = PWSTR::null();
            // SAFETY: the descriptor is valid, and the string is freed after it is copied.
            unsafe {
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    psd.0,
                    SDDL_REVISION_1,
                    info,
                    &mut raw,
                    None,
                )
                .expect("to string");
                let text = raw.to_string().expect("UTF-16");
                let _ = LocalFree(Some(HLOCAL(raw.0.cast())));
                text
            }
        };
        let mut psd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the pipe handle is valid, and the descriptor is freed by `SecurityDescriptor`.
        let status = unsafe {
            GetSecurityInfo(
                *server.handle,
                SE_KERNEL_OBJECT,
                info,
                None,
                None,
                None,
                None,
                Some(&mut psd),
            )
        };
        assert_eq!(status, ERROR_SUCCESS);
        let sid = current_user_sid().expect("SID");
        // The expectation goes through the same API, since it abbreviates well-known accounts.
        let expected = SecurityDescriptor::parse(&format!("O:{sid}D:P(A;;FA;;;{sid})"))
            .expect("expected descriptor");
        assert_eq!(to_sddl(&SecurityDescriptor(psd)), to_sddl(&expected));
    }

    /// Nothing is written to a pipe whose owner is not the expected account (#3221). The pipe is
    /// ours here, so the expected account is replaced instead.
    #[test]
    fn foreign_owner_is_not_sent_to() {
        let name = test_pipe_name("foreign");
        let server = primary(&name);
        let client = PipeClient {
            pipe_name: &name,
            owner_sid: "S-1-5-18",
            ..own(&name)
        };
        assert_unverified(client.send_command(&IpcCommand::Activate, BUSY_WAIT));
        assert_eq!(server.accept_one(), None, "the squatter received a message");
    }

    /// A pipe that refuses the connection is not taken for our instance (#3221).
    #[test]
    fn denied_open_is_unverified() {
        let name = test_pipe_name("denied");
        let descriptor = SecurityDescriptor::parse("D:P").expect("descriptor");
        let attributes = descriptor.attributes();
        let wide = to_wide(&name);
        // SAFETY: the name and the descriptor live during the call, and the handle is owned here.
        let squatter = unsafe {
            Owned::new(CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_WAIT,
                1,
                0,
                0,
                0,
                Some(&attributes),
            ))
        };
        assert!(!squatter.is_invalid(), "squatting pipe");
        assert!(matches!(acquire(&name), InstanceRole::Secondary));
        assert_unverified(own(&name).forward(Some(&IpcCommand::Activate), &[]));
        assert_unverified(own(&name).forward(None, &[]));
        // A refused hint ends there too.
        assert_unverified(own(&name).forward(Some(&IpcCommand::Activate), &["srv".to_string()]));
        for command in [Some(&IpcCommand::Activate), None] {
            assert!(matches!(
                settle(Some(&name), command, &[]),
                Launch::Start(None)
            ));
        }
    }

    /// A pipe kept busy is waited for, and then given up as busy (#3221).
    #[test]
    fn busy_pipe_is_given_up_after_the_wait() {
        let name = test_pipe_name("busy");
        let _server = primary(&name);
        let _holder = raw_client(&name);
        let wait = CLIENT_RETRY_INTERVAL * 4;
        let start = Instant::now();
        let sent = own(&name).send_command(&IpcCommand::Activate, wait);
        assert!(matches!(sent, Err(SendError::Busy(_))), "{sent:?}");
        assert!(start.elapsed() >= wait, "gave up before the wait was over");
    }

    /// With nothing to hand over, our own instance is confirmed without a message (#3221).
    #[test]
    fn probe_confirms_our_instance_without_a_message() {
        let name = test_pipe_name("probe");
        let server = primary(&name);
        own(&name)
            .forward(None, &["srv".to_string()])
            .expect("our own pipe");
        assert_eq!(server.accept_one(), None);
    }

    /// A pipe that is gone is not taken for our instance (#3221).
    #[test]
    fn missing_pipe_is_unverified() {
        assert_unverified(own(&test_pipe_name("missing")).forward(None, &[]));
    }

    /// Once the hint was delivered the instance is confirmed, so a pipe that stays busy is a
    /// failure to report and not a reason to start a second instance.
    #[test]
    fn busy_after_a_delivered_hint_is_a_failure() {
        let name = test_pipe_name("hint-busy");
        let _server = primary(&name);
        let client = PipeClient {
            hinted_busy_wait: CLIENT_RETRY_INTERVAL,
            ..own(&name)
        };
        let sent = client.forward(Some(&IpcCommand::Activate), &["srv".to_string()]);
        assert!(matches!(sent, Err(SendError::Failed(_))), "{sent:?}");
    }

    /// The whole decision with an instance of our own: start with the server, then hand over, and
    /// with nothing to hand over just exit.
    #[test]
    fn settle_starts_first_and_hands_over_later() {
        let name = test_pipe_name("settle");
        let Launch::Start(Some(server)) = settle(Some(&name), None, &[]) else {
            panic!("the first launch starts with the server");
        };
        assert!(matches!(
            settle(Some(&name), Some(&IpcCommand::Activate), &[]),
            Launch::Exit
        ));
        assert_eq!(
            server.accept_one(),
            Some(Incoming::Command(IpcCommand::Activate))
        );
        std::thread::scope(|scope| {
            let tray = scope.spawn(|| settle(Some(&name), None, &[]));
            assert_eq!(server.accept_one(), None);
            assert!(matches!(tray.join().expect("tray"), Launch::Exit));
        });
        assert!(matches!(settle(None, None, &[]), Launch::Start(None)));
    }

    /// When the first instance disappears while a launch is trying to reach it, that launch takes
    /// the name instead of starting without a server.
    #[test]
    fn settle_takes_the_name_of_an_instance_that_exits() {
        let name = test_pipe_name("exits");
        let server = primary(&name);
        let holder = raw_client(&name);
        std::thread::scope(|scope| {
            let launch = scope.spawn(|| settle(Some(&name), Some(&IpcCommand::Activate), &[]));
            // Busy until here, so the launch has seen the pipe.
            std::thread::sleep(CLIENT_RETRY_INTERVAL * 6);
            drop(holder);
            drop(server);
            assert!(matches!(
                launch.join().expect("launch"),
                Launch::Start(Some(_))
            ));
        });
    }

    /// A confirmed instance that drops the connection in the middle of the message is reported.
    #[test]
    fn write_failure_to_our_instance_is_a_failure() {
        let name = test_pipe_name("write");
        let server = primary(&name);
        // Larger than the pipe buffer, so the write waits for a reader.
        let big = IpcCommand::ShowFolders(vec![PathBuf::from("x".repeat(MAX_MESSAGE / 2))]);
        let sender = {
            let name = name.clone();
            std::thread::spawn(move || own(&name).send_command(&big, BUSY_WAIT))
        };
        crate::tests::wait::until(
            || {
                let mut available = 0u32;
                // SAFETY: the pipe handle is valid, and `available` lives during the call.
                let peeked = unsafe {
                    PeekNamedPipe(*server.handle, None, 0, None, Some(&mut available), None)
                };
                peeked.is_ok() && available > 0
            },
            "the first bytes of the message",
        );
        drop(server);
        let sent = sender.join().expect("sender");
        assert!(matches!(sent, Err(SendError::Failed(_))), "{sent:?}");
    }

    /// A command just over the limit is reported, and not taken as handed over because the pipe
    /// accepted its last byte; one at the limit arrives.
    #[test]
    fn command_over_the_limit_is_a_failure() {
        let name = test_pipe_name("send-limit");
        let server = primary(&name);
        let overhead = IpcCommand::ShowFolders(vec![PathBuf::new()])
            .serialize()
            .expect("json")
            .len();
        for (len, fits) in [(MAX_MESSAGE, true), (MAX_MESSAGE + 1, false)] {
            let cmd = IpcCommand::ShowFolders(vec![PathBuf::from("x".repeat(len - overhead))]);
            let (sent, received) = std::thread::scope(|scope| {
                let sender = scope.spawn(|| own(&name).send_command(&cmd, BUSY_WAIT));
                let received = server.accept_one();
                (sender.join().expect("sender"), received)
            });
            if fits {
                assert!(sent.is_ok(), "{sent:?}");
                assert!(received == Some(Incoming::Command(cmd)), "not received");
            } else {
                assert!(matches!(sent, Err(SendError::Failed(_))), "{sent:?}");
                assert!(received.is_none());
            }
        }
    }

    /// Sends `body` from a thread and returns what the server received.
    fn receive(server: &PipeServer, name: &str, body: Vec<u8>) -> Option<Incoming> {
        let mut client = raw_client(name);
        let writer = std::thread::spawn(move || {
            // Fails when the server disconnects in the middle, which is what is expected of an
            // oversized message.
            let _ = client.write_all(&body);
        });
        let received = server.accept_one();
        writer.join().expect("writer");
        received
    }

    /// A valid command padded with JSON whitespace to `len` bytes.
    fn padded_command(len: usize) -> Vec<u8> {
        let mut body = IpcCommand::Activate.serialize().expect("json").into_bytes();
        body.resize(len, b' ');
        body
    }

    fn assert_still_serving(server: &PipeServer, name: &str) {
        std::thread::scope(|scope| {
            let sender = scope.spawn(|| own(name).send_command(&IpcCommand::Activate, BUSY_WAIT));
            assert_eq!(
                server.accept_one(),
                Some(Incoming::Command(IpcCommand::Activate))
            );
            sender.join().expect("sender").expect("send");
        });
    }

    #[test]
    fn message_at_limit_is_accepted() {
        let name = test_pipe_name("limit");
        let server = primary(&name);
        assert_eq!(
            receive(&server, &name, padded_command(MAX_MESSAGE)),
            Some(Incoming::Command(IpcCommand::Activate))
        );
    }

    /// A larger message is dropped as a whole, and the server goes on (#3221).
    #[test]
    fn oversized_message_is_dropped() {
        let name = test_pipe_name("oversized");
        let server = primary(&name);
        assert_eq!(
            receive(&server, &name, padded_command(MAX_MESSAGE + 1)),
            None
        );
        assert_still_serving(&server, &name);
    }

    /// A client that connects and says nothing is disconnected (#3221). Without the timeout the
    /// connection is released after a while anyway, so the test fails instead of hanging.
    #[test]
    fn silent_client_times_out() {
        let name = test_pipe_name("silent");
        let mut server = primary(&name);
        server.read_timeout = Duration::from_millis(100);
        let client = raw_client(&name);
        let (done, released) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let timed_out = released
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .is_ok();
            drop(client);
            timed_out
        });
        assert_eq!(server.accept_one(), None);
        let _ = done.send(());
        assert!(holder.join().expect("holder"), "the read never timed out");
        server.read_timeout = READ_TIMEOUT;
        assert_still_serving(&server, &name);
    }

    /// The limit covers the whole connection: sending a byte now and then does not extend it
    /// (#3221).
    #[test]
    fn trickling_client_times_out() {
        let name = test_pipe_name("trickle");
        let mut server = primary(&name);
        server.read_timeout = Duration::from_millis(300);
        let mut client = raw_client(&name);
        let (done, released) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let start = Instant::now();
            while start.elapsed() < crate::tests::wait::ASYNC_RESULT_TIMEOUT {
                let _ = client.write_all(b" ");
                if released.recv_timeout(Duration::from_millis(20)).is_ok() {
                    return true;
                }
            }
            false
        });
        assert_eq!(server.accept_one(), None);
        let _ = done.send(());
        assert!(holder.join().expect("holder"), "the read never timed out");
        server.read_timeout = READ_TIMEOUT;
        assert_still_serving(&server, &name);
    }
}
