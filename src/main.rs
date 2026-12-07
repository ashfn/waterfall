//! Draws pictures in the Chrome DevTools Network overview strip.
//!
//! The strip gives every connection its own row and draws every request on that
//! connection as a bar from when it was sent to when its response finished. So
//! one painted row = one keep-alive connection, one run of painted cells = one
//! request that this server holds open for (run length × ms per column).
//!
//! Endpoints (all tiny, all HTTP/1.1 keep-alive):
//!   GET  /                       the page (single HTML file, built into the binary)
//!   POST /p                      body: rows of '#'/'.' joined by '\n'  →  plan id
//!   GET  /w                      warm-up: opens a row's connection, answers at once
//!   GET  /s/{plan}/{i}/{u}/{lag} run i of plan: headers at once (blue bar), body after
//!                                len × u − lag microseconds (lag = round trip + how
//!                                late the browser sent it), so no shared clock needed.
//!
//! Rows are told apart by connection, so they need separate origins: either
//! separate ports (PORT+1 ..= PORT+10, used on localhost) or subdomains
//! r0.host … r9.host on the same port (the Host header is ignored).
//!
//! Performance choices:
//!   * one single-threaded tokio runtime per core, no work stealing; on Linux each
//!     has its own SO_REUSEPORT listeners so the kernel spreads connections
//!   * hand-rolled routing on top of httparse; no framework, no JSON
//!   * every fixed response is a prebuilt static byte string; the page is
//!     precompressed once at startup
//!   * plans live in a fixed ring of slots indexed by id: no hashing, no map lock
//!   * one buffer per connection, reused for every request; mimalloc for the rest

use std::io::Write as _;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{sleep, Instant};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const INDEX_HTML: &[u8] = include_bytes!("../static/index.html");

const ROWS: u16 = 10; // row ports / max painted rows
const MAX_COLS: usize = 120;
const MAX_HOLD_US: u64 = 10_000_000; // never hold a request longer than 10s
const IDLE: Duration = Duration::from_secs(15); // close idle keep-alive connections
const BUF: usize = 8192; // per-connection request buffer
const PLAN_SLOTS: usize = 1 << 16; // plans kept until 65,536 newer ones replace them

// tokio's timer rounds every sleep up to the next whole millisecond (~0.5ms
// long on average), and waking and writing take a little more. Measured with
// the load tester: asking for 1.2ms less centres bar ends on their target.
const TIMER_SLACK_US: u64 = 1200;

// Headers are trimmed to what each response needs (every byte is sent tens of
// times per drawing). The page fetches with cache: 'no-store', so no
// Cache-Control here. Warm-ups allow Timing-Allow-Origin so the page can read
// their round trip; runs only need CORS so the page can wait for the body.
macro_rules! cors {
    () => {
        "Access-Control-Allow-Origin: *\r\n"
    };
}
static WARM: &[u8] =
    concat!("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n", cors!(), "Timing-Allow-Origin: *\r\n\r\nok").as_bytes();
static SEG_HEAD: &[u8] = concat!("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n", cors!(), "\r\n").as_bytes();
static SEG_FULL: &[u8] = concat!("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n", cors!(), "\r\n#").as_bytes();
static NO_CONTENT: &[u8] = b"HTTP/1.1 204 No Content\r\n\r\n";
static NOT_FOUND: &[u8] = concat!("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n", cors!(), "\r\n").as_bytes();
static BAD: &[u8] = b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
static TOO_BIG: &[u8] = b"HTTP/1.1 413 Payload Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

// ---------- plans ----------

struct Slot {
    id: u32,
    lens: Box<[u16]>,
}

struct Plans {
    slots: Box<[Mutex<Slot>]>,
    next: AtomicU32,
}

fn plans() -> &'static Plans {
    static P: OnceLock<Plans> = OnceLock::new();
    P.get_or_init(|| Plans {
        slots: (0..PLAN_SLOTS).map(|_| Mutex::new(Slot { id: 0, lens: Box::new([]) })).collect(),
        next: AtomicU32::new(1),
    })
}

fn store_plan(lens: Box<[u16]>) -> u32 {
    let p = plans();
    let mut id = p.next.fetch_add(1, Ordering::Relaxed);
    if id == 0 {
        id = p.next.fetch_add(1, Ordering::Relaxed); // 0 means "empty slot"
    }
    *p.slots[id as usize & (PLAN_SLOTS - 1)].lock().unwrap() = Slot { id, lens };
    id
}

fn run_len(id: u32, idx: u32) -> Option<u16> {
    let slot = plans().slots[id as usize & (PLAN_SLOTS - 1)].lock().unwrap();
    if slot.id == id { slot.lens.get(idx as usize).copied() } else { None }
}

/// Body: rows of '#' (ink) and '.' joined by '\n'. Returns each run's length,
/// row by row, left to right (the client numbers runs the same way).
fn parse_plan(body: &[u8]) -> Option<Box<[u16]>> {
    let mut end = body.len();
    while end > 0 && matches!(body[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    let mut lens = Vec::with_capacity(128);
    for (r, line) in body[..end].split(|&b| b == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if r >= ROWS as usize || line.len() > MAX_COLS {
            return None;
        }
        let mut run = 0u16;
        for &b in line {
            match b {
                b'#' => run += 1,
                b'.' => {
                    if run > 0 {
                        lens.push(run);
                        run = 0;
                    }
                }
                _ => return None,
            }
        }
        if run > 0 {
            lens.push(run);
        }
    }
    Some(lens.into_boxed_slice())
}

// ---------- routing ----------

#[derive(Clone, Copy)]
enum Route {
    Index,
    Warm,
    Seg { plan: u32, idx: u32, unit_us: u64, lag_us: u64 },
    Plan,
    Favicon,
    NotFound,
}

fn parse_u64(s: &str) -> Option<u64> {
    if s.is_empty() || s.len() > 19 {
        return None;
    }
    let mut v = 0u64;
    for b in s.bytes() {
        let d = b.wrapping_sub(b'0');
        if d > 9 {
            return None;
        }
        v = v * 10 + d as u64;
    }
    Some(v)
}

fn route(method: &str, path: &str) -> Route {
    let path = path.split('?').next().unwrap_or(path);
    match (method, path) {
        ("GET", "/" | "/index.html") => Route::Index,
        ("GET", "/w") => Route::Warm,
        ("POST", "/p") => Route::Plan,
        ("GET", "/favicon.ico") => Route::Favicon,
        ("GET", p) if p.starts_with("/s/") => {
            let mut it = p[3..].split('/');
            let mut next = || it.next().and_then(parse_u64);
            match (next(), next(), next(), next()) {
                (Some(plan), Some(idx), Some(u), Some(lag)) if plan <= u32::MAX as u64 && idx <= u32::MAX as u64 => {
                    Route::Seg { plan: plan as u32, idx: idx as u32, unit_us: u.min(MAX_HOLD_US), lag_us: lag }
                }
                _ => Route::NotFound,
            }
        }
        _ => Route::NotFound,
    }
}

struct Head {
    route: Route,
    body_len: usize,
    deflate: bool,
    close: bool,
}

/// Parse one request head from the front of `buf`. Ok(None) = need more bytes.
fn parse_head(buf: &[u8]) -> Result<Option<(Head, usize)>, ()> {
    let mut headers = [httparse::EMPTY_HEADER; 48];
    let mut req = httparse::Request::new(&mut headers);
    let n = match req.parse(buf) {
        Ok(httparse::Status::Complete(n)) => n,
        Ok(httparse::Status::Partial) => return Ok(None),
        Err(_) => return Err(()),
    };
    let mut head = Head {
        route: route(req.method.unwrap_or(""), req.path.unwrap_or("")),
        body_len: 0,
        deflate: false,
        close: req.version == Some(0),
    };
    for h in req.headers.iter() {
        if h.name.eq_ignore_ascii_case("content-length") {
            head.body_len = std::str::from_utf8(h.value).ok().and_then(|v| parse_u64(v.trim())).ok_or(())? as usize;
        } else if h.name.eq_ignore_ascii_case("accept-encoding") {
            head.deflate = h.value.windows(7).any(|w| w.eq_ignore_ascii_case(b"deflate"));
        } else if h.name.eq_ignore_ascii_case("connection") {
            let v = h.value;
            if v.windows(5).any(|w| w.eq_ignore_ascii_case(b"close")) {
                head.close = true;
            } else if v.windows(10).any(|w| w.eq_ignore_ascii_case(b"keep-alive")) {
                head.close = false;
            }
        }
    }
    Ok(Some((head, n)))
}

// ---------- connections ----------

struct Pages {
    plain: &'static [u8],
    deflate: &'static [u8],
}

fn pages() -> &'static Pages {
    static P: OnceLock<Pages> = OnceLock::new();
    P.get_or_init(|| {
        let build = |body: &[u8], encoding: &str| -> &'static [u8] {
            let mut v = Vec::with_capacity(body.len() + 256);
            write!(
                v,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n{}Cache-Control: no-store\r\nVary: Accept-Encoding\r\n\r\n",
                body.len(),
                encoding
            )
            .unwrap();
            v.extend_from_slice(body);
            Box::leak(v.into_boxed_slice())
        };
        // "deflate" in HTTP means zlib-wrapped deflate.
        let z = miniz_oxide::deflate::compress_to_vec_zlib(INDEX_HTML, 10);
        Pages { plain: build(INDEX_HTML, ""), deflate: build(&z, "Content-Encoding: deflate\r\n") }
    })
}

/// Read more bytes into `buf[*filled..]`, closing the connection (Err) if the
/// client hangs up or stays silent for IDLE. The idle timer is one long-lived
/// entry per connection that is only re-armed when it fires early, instead of a
/// timer created and cancelled around every read.
async fn read_more(
    s: &mut TcpStream,
    buf: &mut [u8],
    filled: &mut usize,
    idle: &mut std::pin::Pin<&mut tokio::time::Sleep>,
    last: &mut Instant,
) -> Result<(), ()> {
    loop {
        tokio::select! {
            biased;
            r = s.read(&mut buf[*filled..]) => match r {
                Ok(n) if n > 0 => {
                    *filled += n;
                    *last = Instant::now();
                    return Ok(());
                }
                _ => return Err(()),
            },
            _ = idle.as_mut() => {
                if last.elapsed() >= IDLE {
                    return Err(());
                }
                idle.as_mut().reset(*last + IDLE);
            }
        }
    }
}

async fn serve(mut s: TcpStream) {
    let _ = s.set_nodelay(true);
    let mut buf = vec![0u8; BUF];
    let mut filled = 0usize;
    let mut out = Vec::new();
    let mut last = Instant::now();
    let idle = sleep(IDLE);
    tokio::pin!(idle);

    loop {
        // Read until one full request head is buffered.
        let (head, head_len) = loop {
            if filled > 0 {
                match parse_head(&buf[..filled]) {
                    Ok(Some(h)) => break h,
                    Ok(None) => {}
                    Err(()) => {
                        let _ = s.write_all(BAD).await;
                        return;
                    }
                }
            }
            if filled == BUF {
                let _ = s.write_all(TOO_BIG).await;
                return;
            }
            if read_more(&mut s, &mut buf, &mut filled, &mut idle, &mut last).await.is_err() {
                return; // closed, error or idle too long
            }
        };

        // Read the body, if any (only /p has one).
        let total = head_len + head.body_len;
        if total > BUF {
            let _ = s.write_all(TOO_BIG).await;
            return;
        }
        while filled < total {
            if read_more(&mut s, &mut buf, &mut filled, &mut idle, &mut last).await.is_err() {
                return;
            }
        }

        let ok = match head.route {
            Route::Seg { plan, idx, unit_us, lag_us } => {
                let len = run_len(plan, idx).unwrap_or(0) as u64;
                let hold = (len * unit_us).saturating_sub(lag_us + TIMER_SLACK_US).min(MAX_HOLD_US);
                if hold < 1000 {
                    s.write_all(SEG_FULL).await.is_ok()
                } else if hold_headers() {
                    // HOLD_HEADERS=1: one write at the end. For proxies that
                    // buffer responses: bars still end on time, but come out
                    // green ("waiting") with a short blue tail.
                    sleep(Duration::from_micros(hold)).await;
                    s.write_all(SEG_FULL).await.is_ok()
                } else {
                    // Headers now, so DevTools shows the bar as "receiving" (blue);
                    // the 1-byte body ends it on time.
                    s.write_all(SEG_HEAD).await.is_ok() && {
                        let want = Instant::now() + Duration::from_micros(hold);
                        sleep(Duration::from_micros(hold)).await;
                        diag::record(Instant::now().saturating_duration_since(want));
                        s.write_all(b"#").await.is_ok()
                    }
                }
            }
            Route::Warm => s.write_all(WARM).await.is_ok(),
            Route::Plan => match parse_plan(&buf[head_len..total]) {
                Some(lens) => {
                    let id = store_plan(lens).to_string();
                    out.clear();
                    write!(
                        out,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\r\n{}",
                        id.len(),
                        id
                    )
                    .unwrap();
                    s.write_all(&out).await.is_ok()
                }
                None => {
                    let _ = s.write_all(BAD).await;
                    return;
                }
            },
            Route::Index => {
                let p = pages();
                s.write_all(if head.deflate { p.deflate } else { p.plain }).await.is_ok()
            }
            Route::Favicon => s.write_all(NO_CONTENT).await.is_ok(),
            Route::NotFound => s.write_all(NOT_FOUND).await.is_ok(),
        };
        if !ok || head.close {
            return;
        }

        // Keep any bytes of a following request (pipelining) and go again.
        buf.copy_within(total..filled, 0);
        filled -= total;
    }
}

async fn accept_loop(l: TcpListener) {
    loop {
        match l.accept().await {
            Ok((s, _)) => {
                tokio::spawn(serve(s));
            }
            // Usually "too many open files": back off briefly instead of spinning.
            Err(_) => sleep(Duration::from_millis(5)).await,
        }
    }
}

static HOLD_HEADERS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[inline]
fn hold_headers() -> bool {
    HOLD_HEADERS.load(Ordering::Relaxed)
}

// ---------- diagnostics (DIAG=1) ----------

/// With DIAG=1, prints once a second how late hold timers fired.
mod diag {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    use std::time::Duration;
    pub static ON: AtomicBool = AtomicBool::new(false);
    static N: AtomicU64 = AtomicU64::new(0);
    static OVER2: AtomicU64 = AtomicU64::new(0);
    static OVER10: AtomicU64 = AtomicU64::new(0);
    static MAX: AtomicU64 = AtomicU64::new(0);
    #[inline]
    pub fn record(late: Duration) {
        if !ON.load(Relaxed) {
            return;
        }
        let us = late.as_micros() as u64;
        N.fetch_add(1, Relaxed);
        if us > 2000 { OVER2.fetch_add(1, Relaxed); }
        if us > 10_000 { OVER10.fetch_add(1, Relaxed); }
        MAX.fetch_max(us, Relaxed);
    }
    pub fn start() {
        ON.store(true, Relaxed);
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_secs(1));
            let n = N.swap(0, Relaxed);
            if n > 0 {
                eprintln!(
                    "holds {n}/s: timer late >2ms {:.1}%, >10ms {:.1}%, max {:.1}ms",
                    OVER2.swap(0, Relaxed) as f64 * 100.0 / n as f64,
                    OVER10.swap(0, Relaxed) as f64 * 100.0 / n as f64,
                    MAX.swap(0, Relaxed) as f64 / 1000.0
                );
            }
        });
    }
}

// ---------- startup ----------

fn bind(addr: SocketAddr, reuse_port: bool) -> std::io::Result<std::net::TcpListener> {
    use socket2::{Domain, Socket, Type};
    let sock = Socket::new(Domain::for_address(addr), Type::STREAM, None)?;
    sock.set_reuse_address(true)?;
    if addr.is_ipv6() {
        // "::" = every address, IPv4 included; "::1" = IPv6 loopback only.
        sock.set_only_v6(!addr.ip().is_unspecified())?;
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if reuse_port {
        sock.set_reuse_port(true)?;
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = reuse_port;
    sock.set_nonblocking(true)?;
    sock.bind(&addr.into())?;
    sock.listen(4096)?;
    Ok(sock.into())
}

fn env_or<T: std::str::FromStr>(key: &str, default: T) -> T {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn main() {
    let port: u16 = env_or("PORT", 7300);
    let row_ports: bool = env_or::<u8>("ROW_PORTS", 1) != 0; // 0 = subdomains on PORT only
    let workers: usize = env_or("WORKERS", std::thread::available_parallelism().map_or(1, |n| n.get()));
    HOLD_HEADERS.store(env_or::<u8>("HOLD_HEADERS", 0) != 0, Ordering::Relaxed);
    if env_or::<u8>("DIAG", 0) != 0 {
        diag::start();
    }
    let bind_list = std::env::var("BIND").unwrap_or_else(|_| "127.0.0.1,::1".into());

    let ports: Vec<u16> = if row_ports { (port..=port + ROWS).collect() } else { vec![port] };
    let mut addrs = Vec::new();
    for ip in bind_list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let ip: std::net::IpAddr = ip.trim_matches(|c| c == '[' || c == ']').parse().expect("bad BIND address");
        for &p in &ports {
            addrs.push(SocketAddr::new(ip, p));
        }
    }

    pages(); // compress the page and set up plan slots before serving
    plans();

    // RUNTIME=mt: tokio's work-stealing runtime (for comparison).
    // Default: one single-threaded runtime per worker thread, no work stealing.
    //   Linux: each worker binds its own sockets with SO_REUSEPORT and the kernel
    //          spreads new connections between them.
    //   macOS: no kernel balancing (workers sharing one listener left one thread
    //          doing most of the work), so one acceptor thread deals connections
    //          out to the workers in turn.
    let mode = std::env::var("RUNTIME").unwrap_or_default();
    let linux = cfg!(any(target_os = "linux", target_os = "android"));
    let bind_all = |reuse_port: bool| -> Vec<std::net::TcpListener> {
        addrs
            .iter()
            .filter_map(|&a| match bind(a, reuse_port) {
                Ok(l) => Some(l),
                Err(e) if a.is_ipv6() => {
                    eprintln!("skipping {a}: {e}");
                    None
                }
                Err(e) => panic!("cannot listen on {a}: {e}"),
            })
            .collect()
    };
    let mut threads = Vec::new();
    let spawn = |name: String, f: Box<dyn FnOnce() + Send>| std::thread::Builder::new().name(name).spawn(f).unwrap();
    let pending = || std::future::pending::<()>();

    let how = if mode == "mt" {
        let listeners = bind_all(false);
        threads.push(spawn("runtime".into(), Box::new(move || {
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(workers).enable_all().build().unwrap();
            rt.block_on(async move {
                for l in listeners {
                    tokio::spawn(accept_loop(TcpListener::from_std(l).unwrap()));
                }
                pending().await;
            });
        })));
        "work-stealing runtime"
    } else if linux {
        for w in 0..workers {
            let listeners = bind_all(true);
            threads.push(spawn(format!("worker-{w}"), Box::new(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                rt.block_on(async move {
                    for l in listeners {
                        tokio::spawn(accept_loop(TcpListener::from_std(l).unwrap()));
                    }
                    pending().await;
                });
            })));
        }
        "per-core runtimes, SO_REUSEPORT"
    } else {
        let mut senders = Vec::new();
        for w in 0..workers {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<std::net::TcpStream>();
            senders.push(tx);
            threads.push(spawn(format!("worker-{w}"), Box::new(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                rt.block_on(async move {
                    while let Some(s) = rx.recv().await {
                        if let Ok(s) = TcpStream::from_std(s) {
                            tokio::spawn(serve(s));
                        }
                    }
                });
            })));
        }
        let listeners = bind_all(false);
        threads.push(spawn("acceptor".into(), Box::new(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let senders = std::sync::Arc::new(senders);
                let next = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                for l in listeners {
                    let (senders, next) = (senders.clone(), next.clone());
                    tokio::spawn(async move {
                        let l = TcpListener::from_std(l).unwrap();
                        loop {
                            match l.accept().await {
                                Ok((s, _)) => {
                                    if let Ok(s) = s.into_std() {
                                        let i = next.fetch_add(1, Ordering::Relaxed) % senders.len();
                                        let _ = senders[i].send(s);
                                    }
                                }
                                Err(_) => sleep(Duration::from_millis(5)).await,
                            }
                        }
                    });
                }
                pending().await;
            });
        })));
        "per-core runtimes, round-robin acceptor"
    };

    let ports_desc = if row_ports { format!("{port} (rows on {}-{})", port + 1, port + ROWS) } else { format!("{port} (row 0 on the page host, rows 1-9 on r1-r9 subdomains)") };
    println!("waterfall: {workers} workers ({how}), listening on {bind_list} port {ports_desc}");
    println!("open http://localhost:{port}");
    for t in threads {
        let _ = t.join();
    }
}
