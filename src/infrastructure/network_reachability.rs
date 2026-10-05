//! ネットワーク共有の到達性プローブ（#1376）。
//!
//! 到達不能な IP の UNC へ `GetFileAttributesW` を掛けると、初回は約 21 秒ブロックする
//! （直後の再問い合わせは SMB の否定キャッシュで即座に返る）。列挙の前に TCP 445 への
//! 接続を短い予算で試し、応答が無いホストへは OS の長いタイムアウトを踏む前に失敗させる。
//!
//! - 判定は**ホスト単位**で、結果はプロセス全域にキャッシュする（到達可 30 秒・不能 10 秒・
//!   不明 10 秒）。
//! - **拒否（`ConnectionRefused`）は到達可**として扱う。ホストは生きており、SMB の可否の判断は
//!   OS に任せる。
//! - **到達不能と言うのは、解決した全アドレスへの接続が予算いっぱい応答しなかったときだけ。**
//!   アドレスは並列に試すので、IPv6 だけ塞がれていて IPv4 で通るホストは到達可になる。
//!   名前解決の失敗・名前解決だけで予算を使い切った・その他のエラーは「分からない」で、
//!   従来どおり OS の経路へ進める。
//! - UNC とマップドライブ以外（ローカル・WebDAV リダイレクター・`DavWWWRoot`・tsclient・WSL）は
//!   プローブしない。
//!
//! 最大で予算ぶん呼び出し元を待たせる。UI スレッドから呼ぶのは、従来それ以上に長く止まっていた
//! 経路（UNC 自動接続の `WNetAddConnection2W`・argv の `is_dir`）の前置きに限る。

use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// 到達性の判定結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reachability {
    /// 応答があった（いずれかのアドレスへ接続成功、または明示的な拒否）。
    Reachable,
    /// 解決した全アドレスへの接続が、予算いっぱい応答しなかった（タイムアウト）か経路が無い。
    Unreachable,
    /// 判定できない（プローブ対象外・名前解決の失敗や予算切れ・その他のエラー）。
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
/// 判定できなかった結果を保持する時間。保存しないと、名前解決の遅いホストへ入り直すたびに
/// 予算ぶん待つ（UNC 自動接続では UI スレッドで）。
const UNKNOWN_TTL: Duration = Duration::from_secs(10);
/// 並列に試すアドレスの上限。
const MAX_ADDRS: usize = 8;
/// 接続の打ち切り（`connect_timeout` が返る時刻）から結果を受け取るまでの猶予。
const COLLECT_GRACE: Duration = Duration::from_millis(250);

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
    let mut segments = unc.strip_prefix(r"\\")?.split('\\');
    let host = segments.next()?;
    if host.is_empty() || host.contains('@') {
        // `\\host@SSL\...` / `\\host@8080\...` は WebDAV リダイレクター（SMB ではない）。
        return None;
    }
    let lower = host.to_ascii_lowercase();
    if matches!(lower.as_str(), "tsclient" | "wsl$" | "wsl.localhost") {
        return None;
    }
    // 素の `\\host\DavWWWRoot\...` も WebDAV の正規の綴り（SMB が失敗した後に WebClient が
    // 80 番で拾う）。445 を通さないホストなので、ここで止めると開けていた場所が開けなくなる。
    if segments
        .next()
        .is_some_and(|share| share.eq_ignore_ascii_case("DavWWWRoot"))
    {
        return None;
    }
    Some(host.to_string())
}

/// 本番のドライブ解決（マップドライブ → UNC）。ネットワークドライブ（`DRIVE_REMOTE`）の
/// ときだけ MPR へ問い合わせる——ローカルドライブの列挙のたびに WNet を呼ばない。
fn resolve_drive_prod(path: &Path) -> Option<String> {
    if !crate::infrastructure::network_path::is_network_path(path) {
        return None;
    }
    crate::infrastructure::local_filesystem::resource_key::unc_of(path)
}

/// 接続を 1 本試す関数。並列の各スレッドへ渡すので `Send + Sync`。
type Connector = Arc<dyn Fn(SocketAddr, Duration) -> io::Result<()> + Send + Sync>;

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
    let Some(remaining) = timeout
        .checked_sub(start.elapsed())
        .filter(|d| !d.is_zero())
    else {
        // 名前解決で予算を使い切った。接続は 1 本も試していないので「分からない」。
        return Reachability::Unknown;
    };
    let connect: Connector =
        Arc::new(|addr, budget| TcpStream::connect_timeout(&addr, budget).map(drop));
    probe_addrs(addrs, remaining, connect)
}

/// 解決済みの `addrs` へ**並列に**接続を試す（どれも同じ `budget`）。
///
/// 1 本ずつ順に試すと、先頭のアドレス（IPv6 など）が黙って捨てられたときに予算を使い切り、
/// 残りを試さないまま「到達不能」と言ってしまう。並列なら全アドレスが予算いっぱい試される。
fn probe_addrs(addrs: Vec<SocketAddr>, budget: Duration, connect: Connector) -> Reachability {
    // 上限で切り落としたアドレスは試していない。試した分が全部無応答でも、残りで通るかもしれない
    // ので、そのときは到達不能と言い切らない（PR#2475 レビュー P2）。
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
            // 猶予を過ぎても返らない接続は、予算いっぱい応答が無かったものとして数える
            // （`connect_timeout` は予算で打ち切るので、ここへ来るのはスレッドの起動遅れくらい）。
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
    verdict(path).0
}

/// `path` のサーバーが到達不能ならそのホスト名を返す（エラー表示用）。
///
/// 判定とホスト名を**同じ 1 回の解決**から取る。別々に解くと、間でマップが外れたときに
/// 「到達不能」なのにホスト名が空になる。
pub fn unreachable_host(path: &Path) -> Option<String> {
    match verdict(path) {
        (Reachability::Unreachable, host) => Some(host.unwrap_or_default()),
        _ => None,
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
        // 不明も短く覚える（名前解決の遅いホストへ入り直すたびに予算ぶん待たない）。
        assert_eq!(
            c.get("u", t0 + Duration::from_secs(9)),
            Some(Reachability::Unknown)
        );
        assert_eq!(c.get("u", t0 + Duration::from_secs(10)), None);
    }

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    /// 先頭のアドレスが黙って捨てられても、後ろのアドレスで通れば到達可（レビュー H1）。
    /// 1 本ずつ順に試す実装だと、先頭で予算を使い切って残りを試さずに到達不能と言う。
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

    /// 到達不能と言うのは全アドレスが応答しなかったときだけ。1 本でも別種の失敗なら不明。
    #[test]
    fn probe_addrs_untried_addresses_are_not_unreachable() {
        // 上限（8 件）を超える 9 件。試せる先頭 8 件は無応答で、試さない 9 件目だけが通るホスト。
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
            "試していないアドレスが残るのに到達不能と言い切った"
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

    /// 到達不能のホスト名は判定と同じ 1 回の解決から取る（レビュー L2）。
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
        // 有効なら同じ入力でプローブし、結果をキャッシュする（2 回目は呼ばない）。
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
