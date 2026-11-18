//! The reachability probe for network shares (#1376).
//!
//! Calling `GetFileAttributesW` on a UNC path with an unreachable IP blocks for about 21 seconds
//! the first time (a re-query right after returns at once thanks to SMB's negative cache). Before
//! enumerating, a TCP 445 connection is tried with a short budget, so that a host that does not
//! respond fails before the OS's long timeout is stepped on.
//!
//! - The decision is **per host**, and the result is cached process-wide (reachable 30 seconds,
//!   unreachable 10 seconds, unknown 10 seconds).
//! - **A refusal (`ConnectionRefused`) is treated as reachable.** The host is alive, and the
//!   judgment of whether SMB is possible is left to the OS.
//! - **"Unreachable" is stated only when the connections to all the resolved addresses got no
//!   response for the whole budget.** The addresses are tried in parallel, so a host where only
//!   IPv6 is blocked but IPv4 gets through is reachable. A name-resolution failure, a budget used
//!   up by name resolution alone, and any other error are "unknown", and proceed to the OS route
//!   as before.
//! - Anything other than UNC and mapped drives (local, the WebDAV redirector, `DavWWWRoot`,
//!   tsclient, WSL) is not probed.
//!
//! It makes the caller wait for the budget at most. Calling it from the UI thread is limited to
//! the preamble of routes that used to stall for longer than that (`WNetAddConnection2W` of UNC
//! auto-connect, and `is_dir` of argv).

use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// The result of a reachability decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reachability {
    /// There was a response (a connection to some address succeeded, or an explicit refusal).
    Reachable,
    /// The connections to all the resolved addresses got no response for the whole budget
    /// (timeout), or there is no route.
    Unreachable,
    /// Cannot be decided (not a probe target, a name-resolution failure or an exhausted budget, or
    /// any other error).
    Unknown,
}

/// The default timeout (milliseconds). The ground for the value is
/// [`NETWORK_REACHABILITY_TIMEOUT_DEFAULT_MS`].
///
/// [`NETWORK_REACHABILITY_TIMEOUT_DEFAULT_MS`]: crate::domain::config::NETWORK_REACHABILITY_TIMEOUT_DEFAULT_MS
pub const DEFAULT_TIMEOUT_MS: u32 = crate::domain::config::NETWORK_REACHABILITY_TIMEOUT_DEFAULT_MS;
/// The SMB port.
const SMB_PORT: u16 = 445;
/// How long a reachable result is kept.
const REACHABLE_TTL: Duration = Duration::from_secs(30);
/// How long an unreachable result is kept.
const UNREACHABLE_TTL: Duration = Duration::from_secs(10);
/// How long an undecidable result is kept. Without keeping it, every re-entry into a host with
/// slow name resolution waits for the budget (on the UI thread in UNC auto-connect).
const UNKNOWN_TTL: Duration = Duration::from_secs(10);
/// The upper limit of addresses tried in parallel.
const MAX_ADDRS: usize = 8;
/// The grace from the cut-off of a connection (the time `connect_timeout` returns) until the
/// result is received.
const COLLECT_GRACE: Duration = Duration::from_millis(250);

static TIMEOUT_MS: AtomicU32 = AtomicU32::new(DEFAULT_TIMEOUT_MS);

/// Sets the probe budget (milliseconds). `0` disables the probe.
pub fn set_timeout_ms(ms: u32) {
    TIMEOUT_MS.store(ms, Ordering::Relaxed);
}

/// Returns the host name of `path` to probe. `None` if it is not a target.
///
/// `resolve_drive` is a function that resolves a drive-letter path to UNC (`\\server\share\...`)
/// (for mapped drives; `None` for a local drive). It is called only for a drive letter.
pub fn probe_target(
    path: &Path,
    resolve_drive: impl Fn(&Path) -> Option<String>,
) -> Option<String> {
    let text = path.to_str()?;
    let unc = unc_text(text).or_else(|| {
        if is_drive_letter(text) {
            let resolved = resolve_drive(path)?;
            unc_text(&resolved)
        } else {
            None
        }
    })?;
    host_of_unc(&unc)
}

fn is_drive_letter(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Aligns a spelling that can be read as UNC to `\\server\share\...`. `None` if it is not UNC.
fn unc_text(text: &str) -> Option<String> {
    let norm = text.replace('/', "\\");
    let lower = norm.to_ascii_lowercase();
    if lower.starts_with(r"\\?\unc\") {
        return Some(format!(r"\\{}", &norm[r"\\?\UNC\".len()..]));
    }
    if norm.starts_with(r"\\?\") || norm.starts_with(r"\\.\") {
        return None;
    }
    if norm.starts_with(r"\\") {
        return Some(norm);
    }
    None
}

fn host_of_unc(unc: &str) -> Option<String> {
    let mut segments = unc.strip_prefix(r"\\")?.split('\\');
    let host = segments.next()?;
    if host.is_empty() || host.contains('@') {
        // `\\host@SSL\...` / `\\host@8080\...` is the WebDAV redirector (not SMB).
        return None;
    }
    let lower = host.to_ascii_lowercase();
    if matches!(lower.as_str(), "tsclient" | "wsl$" | "wsl.localhost") {
        return None;
    }
    // A plain `\\host\DavWWWRoot\...` is also a canonical WebDAV spelling (after SMB fails,
    // WebClient picks it up on port 80). It is a host that does not pass 445, so stopping it here
    // would make a place that used to open no longer open.
    if segments
        .next()
        .is_some_and(|share| share.eq_ignore_ascii_case("DavWWWRoot"))
    {
        return None;
    }
    Some(host.to_string())
}

/// The production drive resolution (mapped drive → UNC). It queries MPR only for a network drive
/// (`DRIVE_REMOTE`) — WNet is not called on every enumeration of local drives.
fn resolve_drive_prod(path: &Path) -> Option<String> {
    if !crate::infrastructure::network_path::is_network_path(path) {
        return None;
    }
    crate::infrastructure::local_filesystem::resource_key::unc_of(path)
}

/// A function that tries one connection. It is handed to each parallel thread, so `Send + Sync`.
type Connector = Arc<dyn Fn(SocketAddr, Duration) -> io::Result<()> + Send + Sync>;

/// Checks the reachability of `host:port` within the budget `timeout`. Name resolution is included
/// in the same budget.
pub fn probe_host(host: &str, port: u16, timeout: Duration) -> Reachability {
    let start = Instant::now();
    // Name resolution can block, so it runs on another thread and is waited for within the budget.
    let (tx, rx) = mpsc::channel();
    let name = host.to_string();
    std::thread::spawn(move || {
        let _ = tx.send(
            (name.as_str(), port)
                .to_socket_addrs()
                .map(|a| a.collect::<Vec<_>>()),
        );
    });
    let addrs = match rx.recv_timeout(timeout) {
        Ok(Ok(addrs)) if !addrs.is_empty() => addrs,
        _ => return Reachability::Unknown,
    };
    let Some(remaining) = timeout
        .checked_sub(start.elapsed())
        .filter(|d| !d.is_zero())
    else {
        // The budget was used up by name resolution. Not one connection was tried, so "unknown".
        return Reachability::Unknown;
    };
    let connect: Connector =
        Arc::new(|addr, budget| TcpStream::connect_timeout(&addr, budget).map(drop));
    probe_addrs(addrs, remaining, connect)
}

/// Tries connections to the resolved `addrs` **in parallel** (all with the same `budget`).
///
/// Trying them one at a time would use up the budget when the first address (IPv6 or the like) is
/// silently dropped, and say "unreachable" without trying the rest. In parallel, every address is
/// tried for the whole budget.
fn probe_addrs(addrs: Vec<SocketAddr>, budget: Duration, connect: Connector) -> Reachability {
    // The addresses cut off by the upper limit have not been tried. Even if all the tried ones are
    // unresponsive, the rest may get through, so in that case "unreachable" is not asserted
    // (PR#2475 review P2).
    let untried = addrs.len() > MAX_ADDRS;
    let addrs: Vec<_> = addrs.into_iter().take(MAX_ADDRS).collect();
    let total = addrs.len();
    let (tx, rx) = mpsc::channel();
    for addr in addrs {
        let tx = tx.clone();
        let connect = connect.clone();
        std::thread::spawn(move || {
            let _ = tx.send(connect(addr, budget));
        });
    }
    drop(tx);

    let deadline = Instant::now() + budget + COLLECT_GRACE;
    let mut unreachable = 0usize;
    let mut received = 0usize;
    while received < total {
        let wait = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Ok(Ok(())) => return Reachability::Reachable,
            Ok(Err(e)) if e.kind() == io::ErrorKind::ConnectionRefused => {
                return Reachability::Reachable;
            }
            Ok(Err(e)) => {
                received += 1;
                if is_unreachable_error(&e) {
                    unreachable += 1;
                }
            }
            // A connection that does not return even after the grace is counted as one that got no
            // response for the whole budget (`connect_timeout` cuts off at the budget, so what
            // comes here is no more than a delay in thread startup).
            Err(mpsc::RecvTimeoutError::Timeout) => {
                unreachable += total - received;
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if total > 0 && unreachable == total && !untried {
        Reachability::Unreachable
    } else {
        Reachability::Unknown
    }
}

fn is_unreachable_error(e: &io::Error) -> bool {
    // WSAETIMEDOUT 10060 / WSAEHOSTUNREACH 10065 / WSAENETUNREACH 10051
    e.kind() == io::ErrorKind::TimedOut || matches!(e.raw_os_error(), Some(10060 | 10065 | 10051))
}

/// The per-host result cache. The time is passed in by the caller (tests can inject it).
#[derive(Default)]
struct ReachabilityCache {
    /// Lowercased host name → (result, expiry time)
    entries: HashMap<String, (Reachability, Instant)>,
}

impl ReachabilityCache {
    fn get(&self, host: &str, now: Instant) -> Option<Reachability> {
        let (r, expires) = self.entries.get(&host.to_ascii_lowercase())?;
        (now < *expires).then_some(*r)
    }

    fn put(&mut self, host: &str, r: Reachability, now: Instant) {
        let ttl = match r {
            Reachability::Reachable => REACHABLE_TTL,
            Reachability::Unreachable => UNREACHABLE_TTL,
            Reachability::Unknown => UNKNOWN_TTL,
        };
        self.entries
            .insert(host.to_ascii_lowercase(), (r, now + ttl));
    }
}

static CACHE: LazyLock<Mutex<ReachabilityCache>> = LazyLock::new(Mutex::default);

#[cfg(test)]
type ProbeOverride = Box<dyn Fn(&Path) -> Reachability>;

#[cfg(test)]
thread_local! {
    static PROBE_OVERRIDE: std::cell::RefCell<Option<ProbeOverride>> =
        const { std::cell::RefCell::new(None) };
}

/// For tests: runs `body` with `check_path` replaced by `probe` for this thread only.
#[cfg(test)]
pub fn with_probe_override<R>(
    probe: impl Fn(&Path) -> Reachability + 'static,
    body: impl FnOnce() -> R,
) -> R {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            PROBE_OVERRIDE.with(|o| *o.borrow_mut() = None);
        }
    }
    PROBE_OVERRIDE.with(|o| *o.borrow_mut() = Some(Box::new(probe)));
    let _reset = Reset;
    body()
}

/// The production entrance that checks the reachability of `path`. Not a probe target, disabled,
/// or unknown gives `Unknown`.
pub fn check_path(path: &Path) -> Reachability {
    verdict(path).0
}

/// Returns the host name if the server of `path` is unreachable (for error display).
///
/// The decision and the host name are taken from **the same single resolution**. Resolved
/// separately, if the mapping comes off in between, the result is "unreachable" with an empty host
/// name.
pub fn unreachable_host(path: &Path) -> Option<String> {
    match verdict(path) {
        (Reachability::Unreachable, host) => Some(host.unwrap_or_default()),
        _ => None,
    }
}

/// Records that `host` was found unreachable by **another process** (#3055).
///
/// The cache is per process, so when a second instance has already spent the budget deciding that
/// the host of an argv path is unreachable, the first instance that receives the forwarded command
/// would spend the same budget again before showing the failure (twice the configured timeout in
/// total). The second instance hands its verdict over the IPC pipe, and the first instance records
/// it here so that the enumeration fails at once. It is kept for the usual unreachable TTL, and it
/// has no effect while the probe is disabled (`check_with` returns `Unknown` before the cache).
/// It replaces any verdict this process already holds for the host, including a cached
/// `Reachable`: the other process has just watched the host stay silent for the whole budget, so
/// the newer observation wins.
pub fn note_unreachable(host: &str) {
    note_with(&CACHE, host, Instant::now());
}

fn note_with(cache: &Mutex<ReachabilityCache>, host: &str, now: Instant) {
    if let Ok(mut c) = cache.lock() {
        c.put(host, Reachability::Unreachable, now);
    }
}

fn verdict(path: &Path) -> (Reachability, Option<String>) {
    #[cfg(test)]
    if let Some(r) = PROBE_OVERRIDE.with(|o| o.borrow().as_ref().map(|f| f(path))) {
        return (r, probe_target(path, |_| None));
    }
    check_with(
        path,
        TIMEOUT_MS.load(Ordering::Relaxed),
        resolve_drive_prod,
        |host, timeout| probe_host(host, SMB_PORT, timeout),
        &CACHE,
        Instant::now(),
    )
}

fn check_with(
    path: &Path,
    timeout_ms: u32,
    resolve_drive: impl Fn(&Path) -> Option<String>,
    prober: impl Fn(&str, Duration) -> Reachability,
    cache: &Mutex<ReachabilityCache>,
    now: Instant,
) -> (Reachability, Option<String>) {
    if timeout_ms == 0 {
        return (Reachability::Unknown, None);
    }
    let Some(host) = probe_target(path, resolve_drive) else {
        return (Reachability::Unknown, None);
    };
    if let Some(hit) = cache.lock().ok().and_then(|c| c.get(&host, now)) {
        return (hit, Some(host));
    }
    let r = prober(&host, Duration::from_millis(u64::from(timeout_ms)));
    if let Ok(mut c) = cache.lock() {
        c.put(&host, r, now);
    }
    (r, Some(host))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn none(_: &Path) -> Option<String> {
        None
    }

    #[test]
    fn probe_target_extracts_unc_host() {
        assert_eq!(
            probe_target(Path::new(r"\\srv\share\a"), none).as_deref(),
            Some("srv")
        );
        assert_eq!(
            probe_target(Path::new(r"\\?\UNC\srv\share"), none).as_deref(),
            Some("srv")
        );
        assert_eq!(
            probe_target(Path::new("//srv/share/a"), none).as_deref(),
            Some("srv")
        );
        let mapped = |p: &Path| {
            assert_eq!(p, Path::new(r"Z:\x"));
            Some(r"\\nas\s".to_string())
        };
        assert_eq!(
            probe_target(Path::new(r"Z:\x"), mapped).as_deref(),
            Some("nas")
        );
    }

    #[test]
    fn probe_target_skips_non_smb_redirectors() {
        for p in [
            r"\\tsclient\C\x",
            r"\\TSCLIENT\C",
            r"\\wsl$\Ubuntu\home",
            r"\\wsl.localhost\Ubuntu",
            r"\\srv@SSL\share",
            r"\\srv@8080\DavWWWRoot\x",
            r"\\example.com\DavWWWRoot\x",
            r"\\example.com\davwwwroot",
            r"C:\x",
            r"\\?\C:\x",
            r"\\.\PhysicalDrive0",
        ] {
            assert_eq!(probe_target(Path::new(p), none), None, "{p}");
        }
    }

    #[test]
    fn probe_host_listening_port_is_reachable() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert_eq!(
            probe_host("127.0.0.1", port, Duration::from_millis(1500)),
            Reachability::Reachable
        );
    }

    #[test]
    fn probe_host_refused_port_is_reachable() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        // Even on receiving an RST, Windows retransmits the SYN before returning ECONNREFUSED
        // (about 2.05 seconds measured). The default budget (2.5 seconds) was chosen to exceed
        // this, but leave some margin so that CI jitter does not cut it off.
        assert_eq!(
            probe_host("127.0.0.1", port, Duration::from_millis(6000)),
            Reachability::Reachable
        );
    }

    #[test]
    fn probe_cache_ttl() {
        let t0 = Instant::now();
        let mut c = ReachabilityCache::default();
        c.put("A", Reachability::Unreachable, t0);
        c.put("b", Reachability::Reachable, t0);
        c.put("u", Reachability::Unknown, t0);
        assert_eq!(
            c.get("a", t0 + Duration::from_secs(9)),
            Some(Reachability::Unreachable)
        );
        assert_eq!(c.get("a", t0 + Duration::from_secs(10)), None);
        assert_eq!(
            c.get("B", t0 + Duration::from_secs(29)),
            Some(Reachability::Reachable)
        );
        assert_eq!(c.get("b", t0 + Duration::from_secs(30)), None);
        // Unknown is remembered for a short time too (so re-entering a host with slow name
        // resolution does not wait for the budget every time).
        assert_eq!(
            c.get("u", t0 + Duration::from_secs(9)),
            Some(Reachability::Unknown)
        );
        assert_eq!(c.get("u", t0 + Duration::from_secs(10)), None);
    }

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    /// Even if the first address is silently dropped, it is reachable if a later address gets
    /// through (review H1). An implementation that tries them one at a time uses up the budget on
    /// the first and says unreachable without trying the rest.
    #[test]
    fn probe_addrs_tries_every_address_within_budget() {
        let v6 = addr("[fd00::1]:445");
        let v4 = addr("192.0.2.1:445");
        let connect: Connector = Arc::new(move |a, budget| {
            if a == v6 {
                std::thread::sleep(budget);
                Err(io::Error::from(io::ErrorKind::TimedOut))
            } else {
                Ok(())
            }
        });
        assert_eq!(
            probe_addrs(vec![v6, v4], Duration::from_millis(300), connect),
            Reachability::Reachable
        );
    }

    /// "Unreachable" is stated only when all addresses did not respond. If even one failed in a
    /// different way, it is unknown.
    #[test]
    fn probe_addrs_untried_addresses_are_not_unreachable() {
        // 9 addresses, exceeding the upper limit (8). A host where the first 8, which can be tried,
        // are unresponsive and only the 9th, which is not tried, gets through.
        let addrs: Vec<SocketAddr> = (1..=MAX_ADDRS + 1)
            .map(|i| addr(&format!("192.0.2.{i}:445")))
            .collect();
        let last = *addrs.last().unwrap();
        let connect: Connector = Arc::new(move |a, _| {
            if a == last {
                Ok(())
            } else {
                Err(io::Error::from(io::ErrorKind::TimedOut))
            }
        });
        assert_ne!(
            probe_addrs(addrs, Duration::from_millis(100), connect),
            Reachability::Unreachable,
            "asserted unreachable although untried addresses remain"
        );
    }

    #[test]
    fn probe_addrs_unreachable_only_when_all_time_out() {
        let a = addr("192.0.2.1:445");
        let b = addr("192.0.2.2:445");
        let timed_out: Connector = Arc::new(|_, _| Err(io::Error::from(io::ErrorKind::TimedOut)));
        assert_eq!(
            probe_addrs(vec![a, b], Duration::from_millis(100), timed_out),
            Reachability::Unreachable
        );
        let mixed: Connector = Arc::new(move |x, _| {
            if x == a {
                Err(io::Error::from(io::ErrorKind::TimedOut))
            } else {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            }
        });
        assert_eq!(
            probe_addrs(vec![a, b], Duration::from_millis(100), mixed),
            Reachability::Unknown
        );
        let refused: Connector =
            Arc::new(|_, _| Err(io::Error::from(io::ErrorKind::ConnectionRefused)));
        assert_eq!(
            probe_addrs(vec![a], Duration::from_millis(100), refused),
            Reachability::Reachable
        );
    }

    /// The host name of an unreachable server is taken from the same single resolution as the
    /// decision (review L2).
    #[test]
    fn unreachable_host_comes_with_the_verdict() {
        let p = Path::new(r"\\10.255.255.1\share");
        assert_eq!(
            with_probe_override(|_| Reachability::Unreachable, || unreachable_host(p)).as_deref(),
            Some("10.255.255.1")
        );
        assert_eq!(
            with_probe_override(|_| Reachability::Unknown, || unreachable_host(p)),
            None
        );
    }

    #[test]
    fn zero_timeout_disables_probe() {
        let cache = Mutex::default();
        let called = std::cell::Cell::new(false);
        let prober = |_: &str, _: Duration| {
            called.set(true);
            Reachability::Unreachable
        };
        let p = Path::new(r"\\srv\share");
        assert_eq!(
            check_with(p, 0, none, prober, &cache, Instant::now()).0,
            Reachability::Unknown
        );
        assert!(!called.get());
        // When enabled, it probes with the same input and caches the result (the second time it is
        // not called).
        let now = Instant::now();
        assert_eq!(
            check_with(p, 100, none, prober, &cache, now),
            (Reachability::Unreachable, Some("srv".to_string()))
        );
        assert!(called.get());
        called.set(false);
        assert_eq!(
            check_with(p, 100, none, prober, &cache, now).0,
            Reachability::Unreachable
        );
        assert!(!called.get());
    }

    /// A verdict handed over from another process is used without probing again (#3055). The host
    /// is matched case-insensitively, as the probe's own results are.
    #[test]
    fn noted_unreachable_host_skips_the_probe() {
        let cache = Mutex::default();
        let now = Instant::now();
        note_with(&cache, "SRV", now);
        let prober = |_: &str, _: Duration| -> Reachability {
            panic!("a noted host must not be probed again")
        };
        assert_eq!(
            check_with(Path::new(r"\\srv\share\a"), 100, none, prober, &cache, now),
            (Reachability::Unreachable, Some("srv".to_string()))
        );
        // It expires with the usual unreachable TTL, after which the host is probed again.
        let later = now + UNREACHABLE_TTL;
        let probed = |_: &str, _: Duration| Reachability::Reachable;
        assert_eq!(
            check_with(Path::new(r"\\srv\share"), 100, none, probed, &cache, later).0,
            Reachability::Reachable
        );
    }

    /// A handed-over verdict does not turn a disabled probe back on.
    #[test]
    fn noted_host_is_ignored_when_probe_disabled() {
        let cache = Mutex::default();
        let now = Instant::now();
        note_with(&cache, "srv", now);
        let prober = |_: &str, _: Duration| -> Reachability { panic!("disabled") };
        assert_eq!(
            check_with(Path::new(r"\\srv\share"), 0, none, prober, &cache, now).0,
            Reachability::Unknown
        );
    }

    /// Depends on the real network (aimed at a black hole). Run manually with
    /// `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn probe_host_blackhole_times_out_within_budget() {
        let start = Instant::now();
        let r = probe_host("10.255.255.1", 445, Duration::from_millis(300));
        assert_eq!(r, Reachability::Unreachable);
        assert!(start.elapsed() < Duration::from_millis(1500));
    }
}
