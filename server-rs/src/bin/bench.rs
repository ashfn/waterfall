//! Load tester for the waterfall server.
//!
//!   bench raw  [--addr 127.0.0.1:7301] [--path /w] [--conns 256] [--secs 10] [--threads 4]
//!       Keep-alive connections firing tiny requests back to back: raw requests/sec.
//!
//!   bench draw [--host 127.0.0.1] [--port 7300] [--visitors 200] [--secs 10] [--unit-ms 25] [--threads 4]
//!       Simulated visitors doing exactly what the page does, over and over: plan,
//!       10 warm-ups on 10 new connections, then every run of a 10×32 picture held
//!       for its length. Reports drawings/sec, requests/sec and how far each bar's
//!       end lands from where it should (what decides if the picture looks right).
//!       --reuse keeps each visitor's connections between drawings, like a browser
//!       reloading within the keep-alive window; without it every drawing is a new visitor.

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinSet;

// "ASHFN" in a 5×7 font, padded to 10 rows × 32 columns: 54 runs.
const PICTURE: [&str; 10] = [
    "................................",
    "..###..####.#...#.#####.#...#...",
    ".#...#.#....#...#.#.....#...#...",
    ".#...#.#....#...#.#.....##..#...",
    ".#####..###.#####.####..#.#.#...",
    ".#...#.....##...#.#.....#..##...",
    ".#...#.....##...#.#.....#...#...",
    ".#...#.####.#...#.#.....#...#...",
    "................................",
    "................................",
];

struct Args(Vec<String>);
impl Args {
    fn get<T: std::str::FromStr>(&self, key: &str, default: T) -> T {
        self.0.iter().position(|a| a == key).and_then(|i| self.0.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(default)
    }
}

async fn connect(addr: &str) -> io::Result<TcpStream> {
    let s = TcpStream::connect(addr).await?;
    s.set_nodelay(true)?;
    // Close with RST so thousands of finished connections don't sit in TIME_WAIT
    // and run the machine out of ports. (Test-client only.)
    socket2::SockRef::from(&s).set_linger(Some(Duration::ZERO))?;
    Ok(s)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn content_length(head: &[u8]) -> Option<usize> {
    let lower: Vec<u8> = head.to_ascii_lowercase();
    let i = find(&lower, b"content-length:")? + 15;
    let rest = &head[i..];
    let end = rest.iter().position(|&b| b == b'\r').unwrap_or(rest.len());
    std::str::from_utf8(&rest[..end]).ok()?.trim().parse().ok()
}

/// Send one request and read one whole response into `buf`. Returns the body offset.
async fn roundtrip(s: &mut TcpStream, req: &[u8], buf: &mut Vec<u8>) -> io::Result<usize> {
    s.write_all(req).await?;
    buf.clear();
    let mut tmp = [0u8; 4096];
    let mut body_at = 0;
    let mut need: Option<usize> = None;
    let mut chunked = false;
    loop {
        if body_at == 0 {
            if let Some(i) = find(buf, b"\r\n\r\n") {
                body_at = i + 4;
                match content_length(&buf[..i]) {
                    Some(n) => need = Some(body_at + n),
                    None => chunked = true,
                }
            }
        }
        if let Some(n) = need {
            if buf.len() >= n {
                return Ok(body_at);
            }
        } else if chunked && buf.ends_with(b"0\r\n\r\n") {
            return Ok(body_at);
        }
        let n = s.read(&mut tmp).await?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

fn pct(sorted: &[i64], p: f64) -> i64 {
    if sorted.is_empty() {
        return 0;
    }
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

// ---------- raw ----------

async fn raw(args: &Args) {
    let addr: String = args.get("--addr", "127.0.0.1:7301".to_string());
    let path: String = args.get("--path", "/w".to_string());
    let conns: usize = args.get("--conns", 256);
    let secs: u64 = args.get("--secs", 10);
    let req: Arc<[u8]> = format!("GET {path} HTTP/1.1\r\nHost: bench\r\n\r\n").into_bytes().into();
    let done = Arc::new(AtomicU64::new(0));
    let start = Instant::now();
    let deadline = start + Duration::from_secs(secs);

    let mut set = JoinSet::new();
    for _ in 0..conns {
        let (addr, req, done) = (addr.clone(), req.clone(), done.clone());
        set.spawn(async move {
            let mut lat = Vec::with_capacity(1 << 16);
            let Ok(mut s) = connect(&addr).await else { return lat };
            let mut buf = Vec::with_capacity(512);
            while Instant::now() < deadline {
                let t = Instant::now();
                if roundtrip(&mut s, &req, &mut buf).await.is_err() {
                    break;
                }
                lat.push(t.elapsed().as_micros() as i64);
                done.fetch_add(1, Ordering::Relaxed);
            }
            lat
        });
    }
    let mut all = Vec::new();
    while let Some(Ok(l)) = set.join_next().await {
        all.extend(l);
    }
    let elapsed = start.elapsed().as_secs_f64();
    all.sort_unstable();
    let n = done.load(Ordering::Relaxed);
    println!(
        "raw {addr}{path}: {conns} conns, {n} requests in {elapsed:.1}s = {:.0} req/s | latency p50 {}µs p99 {}µs max {}µs",
        n as f64 / elapsed,
        pct(&all, 0.5),
        pct(&all, 0.99),
        all.last().copied().unwrap_or(0)
    );
}

// ---------- draw ----------

#[derive(Clone, Copy)]
struct Seg {
    id: usize,
    col: usize,
    len: usize,
}

#[derive(Default)]
struct Stats {
    draws: AtomicU64,
    requests: AtomicU64,
    failed: AtomicU64,
    end_err: Mutex<Vec<i64>>, // µs: where the bar ended vs where it should
    late: Mutex<Vec<i64>>,    // µs: how late the request left vs plan
}

fn runs() -> Vec<Vec<Seg>> {
    let mut id = 0;
    PICTURE
        .iter()
        .map(|row| {
            let b = row.as_bytes();
            let mut out = Vec::new();
            let mut c = 0;
            while c < b.len() {
                if b[c] != b'#' {
                    c += 1;
                    continue;
                }
                let s = c;
                while c < b.len() && b[c] == b'#' {
                    c += 1;
                }
                out.push(Seg { id, col: s, len: c - s });
                id += 1;
            }
            out
        })
        .collect()
}

/// Connections a visitor keeps between drawings with --reuse (like a browser
/// reloading within the keep-alive window). Without it every drawing is a new visitor.
#[derive(Default)]
struct Kept {
    main: Option<TcpStream>,
    rows: Vec<TcpStream>,
}

async fn one_draw(host: &str, port: u16, unit_us: u64, rows: &Arc<Vec<Vec<Seg>>>, stats: &Arc<Stats>, kept: &mut Kept) -> io::Result<()> {
    let mut buf = Vec::with_capacity(1024);
    // Plan, on the "page" connection.
    let mut main = match kept.main.take() {
        Some(c) => c,
        None => connect(&format!("{host}:{port}")).await?,
    };
    let body = PICTURE.join("\n");
    let req = format!("POST /p HTTP/1.1\r\nHost: bench\r\nContent-Length: {}\r\n\r\n{body}", body.len());
    let at = roundtrip(&mut main, req.as_bytes(), &mut buf).await?;
    let plan: u64 = std::str::from_utf8(&buf[at..]).ok().and_then(|s| s.trim().parse().ok()).ok_or(io::ErrorKind::InvalidData)?;
    stats.requests.fetch_add(1, Ordering::Relaxed);
    let mut old_rows = std::mem::take(&mut kept.rows).into_iter();

    // One new connection per row, warmed up in order, timing round trips.
    let mut conns = Vec::with_capacity(rows.len());
    let mut trips = Vec::with_capacity(rows.len());
    for r in 0..rows.len() {
        let mut c = match old_rows.next() {
            Some(c) => c,
            None => connect(&format!("{host}:{}", port + 1 + r as u16)).await?,
        };
        // Like the page: time the request itself, not opening the connection.
        let t = Instant::now();
        roundtrip(&mut c, b"GET /w HTTP/1.1\r\nHost: bench\r\n\r\n", &mut buf).await?;
        trips.push(t.elapsed());
        conns.push(c);
    }
    stats.requests.fetch_add(rows.len() as u64, Ordering::Relaxed);
    trips.sort();
    let rtt = trips[trips.len() / 2];

    let unit = Duration::from_micros(unit_us);
    let art_start = Instant::now() + unit * 2;
    let mut set = JoinSet::new();
    for (r, mut c) in conns.into_iter().enumerate() {
        let (rows, stats) = (rows.clone(), stats.clone());
        set.spawn(async move {
            let mut buf = Vec::with_capacity(512);
            let (mut ends, mut lates) = (Vec::new(), Vec::new());
            for seg in &rows[r] {
                let planned = art_start + unit * seg.col as u32;
                tokio::time::sleep_until(planned.into()).await;
                let sent = Instant::now();
                let late = sent.saturating_duration_since(planned);
                let lag = (rtt + late).as_micros();
                let req = format!("GET /s/{plan}/{}/{unit_us}/{lag} HTTP/1.1\r\nHost: bench\r\n\r\n", seg.id);
                roundtrip(&mut c, req.as_bytes(), &mut buf).await?;
                let end = Instant::now();
                let target_end = planned + unit * seg.len as u32;
                let err = if end >= target_end { (end - target_end).as_micros() as i64 } else { -((target_end - end).as_micros() as i64) };
                ends.push(err);
                lates.push(late.as_micros() as i64);
                stats.requests.fetch_add(1, Ordering::Relaxed);
            }
            stats.end_err.lock().unwrap().extend(ends);
            stats.late.lock().unwrap().extend(lates);
            io::Result::Ok((r, c))
        });
    }
    let mut back = Vec::new();
    while let Some(res) = set.join_next().await {
        back.push(res.map_err(|_| io::ErrorKind::Other)??);
    }
    back.sort_by_key(|(r, _)| *r);
    kept.rows = back.into_iter().map(|(_, c)| c).collect();
    kept.main = Some(main);
    stats.draws.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

async fn draw(args: &Args) {
    let host: String = args.get("--host", "127.0.0.1".to_string());
    let port: u16 = args.get("--port", 7300);
    let visitors: usize = args.get("--visitors", 200);
    let secs: u64 = args.get("--secs", 10);
    let unit_us: u64 = (args.get::<f64>("--unit-ms", 25.0) * 1000.0) as u64;
    let reuse = args.0.iter().any(|a| a == "--reuse");
    let rows = Arc::new(runs());
    let stats = Arc::new(Stats::default());
    let start = Instant::now();
    let deadline = start + Duration::from_secs(secs);

    let mut set = JoinSet::new();
    for v in 0..visitors {
        let (host, rows, stats) = (host.clone(), rows.clone(), stats.clone());
        set.spawn(async move {
            // Spread start times so visitors don't all connect in the same instant.
            tokio::time::sleep(Duration::from_micros((v as u64 * 7919) % 1_000_000)).await;
            let mut kept = Kept::default();
            while Instant::now() < deadline {
                if one_draw(&host, port, unit_us, &rows, &stats, &mut kept).await.is_err() {
                    stats.failed.fetch_add(1, Ordering::Relaxed);
                    kept = Kept::default();
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                if !reuse {
                    kept = Kept::default();
                }
            }
        });
    }
    while set.join_next().await.is_some() {}
    let elapsed = start.elapsed().as_secs_f64();

    let mut ends = std::mem::take(&mut *stats.end_err.lock().unwrap());
    let mut lates = std::mem::take(&mut *stats.late.lock().unwrap());
    ends.sort_unstable();
    lates.sort_unstable();
    let abs: Vec<i64> = {
        let mut a: Vec<i64> = ends.iter().map(|e| e.abs()).collect();
        a.sort_unstable();
        a
    };
    let over = |ms: i64| abs.iter().filter(|&&e| e > ms * 1000).count() as f64 / abs.len().max(1) as f64 * 100.0;
    let draws = stats.draws.load(Ordering::Relaxed);
    let reqs = stats.requests.load(Ordering::Relaxed);
    println!(
        "draw{}: {visitors} visitors, unit {:.0}ms | {draws} drawings ({:.0}/s), {:.0} req/s, {} failed | \
         bar end error p50 {:+.1}ms p99 |{:.1}|ms max |{:.1}|ms, >2ms {:.1}%, >5ms {:.2}% | sent late p99 {:.1}ms",
        if reuse { " (reused connections)" } else { "" },
        unit_us as f64 / 1000.0,
        draws as f64 / elapsed,
        reqs as f64 / elapsed,
        stats.failed.load(Ordering::Relaxed),
        pct(&ends, 0.5) as f64 / 1000.0,
        pct(&abs, 0.99) as f64 / 1000.0,
        abs.last().copied().unwrap_or(0) as f64 / 1000.0,
        over(2),
        over(5),
        pct(&lates, 0.99) as f64 / 1000.0,
    );
}

fn main() {
    let args = Args(std::env::args().collect());
    let threads: usize = args.get("--threads", 4);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(threads).enable_all().build().unwrap();
    match args.0.get(1).map(String::as_str) {
        Some("raw") => rt.block_on(raw(&args)),
        Some("draw") => rt.block_on(draw(&args)),
        _ => eprintln!("usage: bench raw|draw [options]  (see the top of src/bin/bench.rs)"),
    }
}
