//! ネットワーク共有の到達性プローブ（#1376）。
//!
//! 到達不能な IP の UNC へ `GetFileAttributesW` を掛けると、初回は約 21 秒ブロックする
//! （直後の再問い合わせは SMB の否定キャッシュで即座に返る）。列挙の前に TCP 445 への
//! 接続を短い予算で試し、応答が無いホストへは OS の長いタイムアウトを踏む前に失敗させる。
//!
//! - 判定は**ホスト単位**で、結果はプロセス全域にキャッシュする（到達可 30 秒・不能 10 秒、
//!   不明は保存しない）。
//! - **拒否（`ConnectionRefused`）は到達可**として扱う。ホストは生きており、SMB の可否の判断は
//!   OS に任せる。名前解決の失敗や予算超過は「分からない」であって到達不能ではない
//!   （従来どおり OS の経路へ進める）。
//! - UNC 以外（ローカル・WebDAV リダイレクター・tsclient・WSL）はプローブしない。
//!
//! 呼び出しはワーカースレッドで行う。UI スレッドからは呼ばない（最大で予算ぶん待つ）。

use std::collections::HashMap;
use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// 到達性の判定結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reachability {
    /// 応答があった（接続成功または明示的な拒否）。
    Reachable,
    /// 予算内に応答が無い、または経路が無い。
    Unreachable,
    /// 判定できない（プローブ対象外・名前解決の失敗・予算超過・その他のエラー）。
    Unknown,
}

/// 既定のタイムアウト（ミリ秒）。値の根拠は [`NETWORK_REACHABILITY_TIMEOUT_DEFAULT_MS`]。
///
/// [`NETWORK_REACHABILITY_TIMEOUT_DEFAULT_MS`]: crate::domain::config::NETWORK_REACHABILITY_TIMEOUT_DEFAULT_MS
pub const DEFAULT_TIMEOUT_MS: u32 = crate::domain::config::NETWORK_REACHABILITY_TIMEOUT_DEFAULT_MS;
/// SMB のポート。
const SMB_PORT: u16 = 445;
/// 到達可の結果を保持する時間。
const REACHABLE_TTL: Duration = Duration::from_secs(30);
/// 到達不能の結果を保持する時間。
const UNREACHABLE_TTL: Duration = Duration::from_secs(10);

static TIMEOUT_MS: AtomicU32 = AtomicU32::new(DEFAULT_TIMEOUT_MS);

/// プローブの予算（ミリ秒）を設定する。`0` はプローブ無効。
pub fn set_timeout_ms(ms: u32) {
    TIMEOUT_MS.store(ms, Ordering::Relaxed);
}

/// `path` のプローブ対象ホスト名を返す。対象外なら `None`。
///
/// `resolve_drive` はドライブレターのパスを UNC（`\\server\share\...`）へ解く関数
/// （マップドライブ用。ローカルドライブでは `None`）。ドライブレターのときだけ呼ぶ。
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

/// UNC として読める綴りを `\\server\share\...` に揃える。UNC でなければ `None`。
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
    let host = unc.strip_prefix(r"\\")?.split('\\').next()?;
    if host.is_empty() || host.contains('@') {
        // `\\host@SSL\...` / `\\host@8080\...` は WebDAV リダイレクター（SMB ではない）。
        return None;
    }
    let lower = host.to_ascii_lowercase();
    if matches!(lower.as_str(), "tsclient" | "wsl$" | "wsl.localhost") {
        return None;
    }
    Some(host.to_string())
}

/// 本番のドライブ解決（マップドライブ → UNC）。
fn resolve_drive_prod(path: &Path) -> Option<String> {
    crate::infrastructure::local_filesystem::resource_key::unc_of(path)
}

/// 本番の解決器でプローブ対象ホスト名を返す。到達不能と判定したパスのエラー表示用。
pub fn server_of(path: &Path) -> Option<String> {
    probe_target(path, resolve_drive_prod)
}

/// `host:port` への到達性を `timeout` の予算内で調べる。名前解決も同じ予算に含める。
pub fn probe_host(host: &str, port: u16, timeout: Duration) -> Reachability {
    let start = Instant::now();
    // 名前解決はブロックしうるので別スレッドで行い、予算で待つ。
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

    let mut tried = 0usize;
    let mut unreachable = 0usize;
    for addr in addrs {
        let Some(remaining) = timeout.checked_sub(start.elapsed()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        tried += 1;
        match TcpStream::connect_timeout(&addr, remaining) {
            Ok(_) => return Reachability::Reachable,
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                return Reachability::Reachable;
            }
            Err(e) if is_unreachable_error(&e) => unreachable += 1,
            Err(_) => {}
        }
    }
    if tried > 0 && unreachable == tried {
        Reachability::Unreachable
    } else {
        Reachability::Unknown
    }
}

fn is_unreachable_error(e: &io::Error) -> bool {
    // WSAETIMEDOUT 10060 / WSAEHOSTUNREACH 10065 / WSAENETUNREACH 10051
    e.kind() == io::ErrorKind::TimedOut || matches!(e.raw_os_error(), Some(10060 | 10065 | 10051))
}

/// ホスト単位の結果キャッシュ。時刻は呼び出し側から渡す（テストで注入できる）。
#[derive(Default)]
struct ReachabilityCache {
    /// 小文字化したホスト名 → (結果, 失効時刻)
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
            Reachability::Unknown => return,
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

/// テスト用: このスレッドの間だけ `check_path` を `probe` に差し替えて `body` を実行する。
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

/// `path` の到達性を調べる本番の入口。プローブ対象外・無効・不明は `Unknown`。
pub fn check_path(path: &Path) -> Reachability {
    #[cfg(test)]
    if let Some(r) = PROBE_OVERRIDE.with(|o| o.borrow().as_ref().map(|f| f(path))) {
        return r;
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
) -> Reachability {
    if timeout_ms == 0 {
        return Reachability::Unknown;
    }
    let Some(host) = probe_target(path, resolve_drive) else {
        return Reachability::Unknown;
    };
    if let Some(hit) = cache.lock().ok().and_then(|c| c.get(&host, now)) {
        return hit;
    }
    let r = prober(&host, Duration::from_millis(u64::from(timeout_ms)));
    if let Ok(mut c) = cache.lock() {
        c.put(&host, r, now);
    }
    r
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
        // Windows は RST を受けても SYN を再送してから ECONNREFUSED を返す（実測で約 2.05 秒）。
        // 既定の予算（2.5 秒）はこれを上回るよう決めてあるが、CI の揺れで切れないよう余裕を取る。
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
        assert_eq!(c.get("u", t0), None);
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
            check_with(p, 0, none, prober, &cache, Instant::now()),
            Reachability::Unknown
        );
        assert!(!called.get());
        // 有効なら同じ入力でプローブし、結果をキャッシュする（2 回目は呼ばない）。
        let now = Instant::now();
        assert_eq!(
            check_with(p, 100, none, prober, &cache, now),
            Reachability::Unreachable
        );
        assert!(called.get());
        called.set(false);
        assert_eq!(
            check_with(p, 100, none, prober, &cache, now),
            Reachability::Unreachable
        );
        assert!(!called.get());
    }

    /// 実ネットワーク依存（ブラックホール宛）。`cargo test -- --ignored` で手動実行する。
    #[test]
    #[ignore]
    fn probe_host_blackhole_times_out_within_budget() {
        let start = Instant::now();
        let r = probe_host("10.255.255.1", 445, Duration::from_millis(300));
        assert_eq!(r, Reachability::Unreachable);
        assert!(start.elapsed() < Duration::from_millis(1500));
    }
}
