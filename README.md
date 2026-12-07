# waterfall

Draws a painted picture in the Chrome DevTools Network overview strip by timing
HTTP requests. One binary; the page (`static/index.html`) is built into it.

```bash
cargo build --release
./target/release/waterfall          # then open http://localhost:7300
```

Hosting: see [DEPLOY.md](DEPLOY.md) (Railway, waterfall.ashfn.com).

`prototype/` holds the original Node.js version (`node prototype/server.js`).

| Env var     | Default          | Meaning |
|-------------|------------------|---------|
| `PORT`      | `7300`           | Page port. Rows use `PORT+1 … PORT+10`. |
| `ROW_PORTS` | `1`              | `0` = no row ports; row 0 is the page host, rows 1-9 are `r1.host … r9.host` on `PORT`. |
| `BIND`      | `127.0.0.1,::1`  | Comma-separated addresses. `::` = everything (public). |
| `WORKERS`   | number of cores  | Worker threads. |
| `RUNTIME`   | per-core         | `mt` = tokio work-stealing runtime instead. |
| `HOLD_HEADERS` | `0`           | `1` = send each run's response in one piece at the end (for buffering proxies). |
| `DIAG`      | `0`              | `1` = print how late hold timers fire, every second. |

`.cargo/config.toml` builds for this machine's CPU (`target-cpu=native`).
Remove it when building for a different machine.

## Load testing

```bash
./target/release/bench raw  --addr 127.0.0.1:7301 --conns 256 --secs 10
./target/release/bench draw --port 7300 --visitors 500 --secs 10 [--reuse]
```

`draw` simulates visitors doing exactly what the page does and reports how far
each bar's end lands from where it should.

## Results (M2 Pro, server and load tester on the same Mac, 4 server threads)

| Test | Result |
|------|--------|
| Raw tiny requests | ~165,000 req/s (Node version: ~70,000) |
| 700 visitors drawing, reused connections | 825 drawings/s, 52,000 req/s, 99% of bar ends within 4.2ms |
| 500 visitors drawing, new connections each time | 580 drawings/s, 36,000 req/s, 99% within 13ms |
| ~1,000 visitors | macOS's loopback networking (one kernel thread) maxes out and timing falls apart |

The limit on this Mac is the kernel's loopback handling, not the server: at
35,000 req/s the server process uses about half a core. A Linux server spreads
network work across cores, so it should go further, but that is untested.
