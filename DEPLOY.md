# Deploying to waterfall.ashfn.com on Railway

One Railway service, built from the `Dockerfile` at the repo root.

## Why it needs 10 domains

The DevTools overview strip gives each **connection** its own row. Over HTTPS
Chrome uses one HTTP/2 connection per hostname, so each row needs its own
hostname:

| Row | Hostname |
|-----|----------|
| 0 | `waterfall.ashfn.com` (the page itself) |
| 1–9 | `r1.waterfall.ashfn.com` … `r9.waterfall.ashfn.com` |

All 10 point at the same service; the server ignores the hostname.

**Don't use a wildcard domain (`*.waterfall.ashfn.com`).** A wildcard
certificate covers every row's hostname, and Chrome then merges them all onto
one HTTP/2 connection, which means one row. Ten separate domains get ten
separate certificates, so Chrome keeps ten connections.

**Plan:** Railway allows 2 custom domains per service on Hobby and 20 on Pro,
so this needs **Pro**.

## Steps

1. **Create the service.** Either:
   - **GitHub:** create a Railway service from the repo (leave Root Directory
     empty). Or:
   - **CLI**, from the repo root: `railway login`, `railway init`, `railway up`.

   Railway finds the `Dockerfile` and `railway.json` (Dockerfile build,
   health check on `/`, always restart) and sets `PORT` itself. Set the service
   variable `PORT=8080` so it matches the port you give the domains.

2. **Pick a region** close to most visitors (Settings → Region). Bars can't be
   shorter than one round trip, so a nearby region means faster, cleaner drawings.

3. **Add the 10 custom domains** (Settings → Networking → Custom Domain), each
   with the target port set to the port the app reports (Railway's `PORT`):
   `waterfall.ashfn.com`, then `r1.waterfall.ashfn.com` … `r9.waterfall.ashfn.com`.

4. **Add DNS records** where ashfn.com's DNS is hosted. For **each** of the
   10 names, Railway shows a `CNAME` (like `xxxxxx.up.railway.app`) and a `TXT`
   record. Add both. Without the TXT record the domain returns 404.
   - **On Cloudflare:** set every record to **DNS only (grey cloud)**. Proxying
     through Cloudflare puts its own HTTP/2 edge and shared certificate in
     front, which merges rows and can hold back responses.

5. **Wait for certificates.** Railway issues them automatically, usually
   within an hour.

## Checking it works

Open https://waterfall.ashfn.com in Chrome, open DevTools → Network, paint
something and click Draw. Then:

- **Rows:** right-click the request table's header → tick **Connection ID**.
  Requests to `waterfall.ashfn.com` and each `rN.` host should each have a
  different ID. If they all share one ID, Chrome merged the connections (see
  the wildcard note above).
- **Colour:** bars should be mostly blue. If they come out green with a blue
  tail, Railway's edge is holding back response headers. Set the service
  variable `HOLD_HEADERS=1` and redeploy: bars stay green but end exactly on
  time instead of being thrown off.

## Settings (service variables)

| Variable | Default (in Dockerfile) | Meaning |
|----------|-------------------------|---------|
| `PORT` | set by Railway | Port to listen on. |
| `BIND` | `::` | Listen on every IPv4 and IPv6 address. |
| `ROW_PORTS` | `0` | Rows use subdomains on `PORT` (not extra ports). |
| `WORKERS` | CPU count | Worker threads. |
| `HOLD_HEADERS` | `0` | `1` = send each response in one piece at the end (for buffering proxies). |
| `DIAG` | `0` | `1` = log hold-timer accuracy every second. |

## Testing the production setup locally

```bash
docker build -t waterfall .
docker run --rm -p 9500:8080 waterfall
```

Then open `http://localhost:9500/?rows=sub` in Chrome. `?rows=sub` uses the
subdomain layout, and Chrome sends `r1.localhost` … `r9.localhost` to this machine.
