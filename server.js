// Draws text / ASCII art in the Chrome DevTools Network *overview* strip
// (the mini timeline above the request list).
//
// How the overview lays out bars: every network CONNECTION gets its own
// horizontal row, and every request sent over that connection is drawn as a
// bar in that row from its start time to its end time. So:
//
//   one pixel row of the art  = one keep-alive connection  = one port here
//   one run of "#" in the row  = one request held open for (run length × unit) ms
//   gaps between runs          = the client simply waits before the next request
//
// The main page is served on MAIN_PORT; art row r is served on ROW_BASE + r.
// Each port is a separate origin, so Chrome keeps a separate connection per row,
// and because requests on a row never overlap it reuses that one connection.
//
// Run:  node server.js   then open http://localhost:7300   (PORT=xxxx to change)

const http = require('http');
const fs = require('fs');
const path = require('path');

const MAIN_PORT = Number(process.env.PORT) || 7300;
const ROW_BASE = MAIN_PORT + 1;
const MAX_ROWS = 40; // ports MAIN_PORT+1 .. MAIN_PORT+40

// 5×7 pixel font. "#" = ink.
const FONT = {
  A: ['.###.', '#...#', '#...#', '#####', '#...#', '#...#', '#...#'],
  B: ['####.', '#...#', '#...#', '####.', '#...#', '#...#', '####.'],
  C: ['.###.', '#...#', '#....', '#....', '#....', '#...#', '.###.'],
  D: ['####.', '#...#', '#...#', '#...#', '#...#', '#...#', '####.'],
  E: ['#####', '#....', '#....', '####.', '#....', '#....', '#####'],
  F: ['#####', '#....', '#....', '####.', '#....', '#....', '#....'],
  G: ['.###.', '#...#', '#....', '#.###', '#...#', '#...#', '.####'],
  H: ['#...#', '#...#', '#...#', '#####', '#...#', '#...#', '#...#'],
  I: ['.###.', '..#..', '..#..', '..#..', '..#..', '..#..', '.###.'],
  J: ['..###', '...#.', '...#.', '...#.', '...#.', '#..#.', '.##..'],
  K: ['#...#', '#..#.', '#.#..', '##...', '#.#..', '#..#.', '#...#'],
  L: ['#....', '#....', '#....', '#....', '#....', '#....', '#####'],
  M: ['#...#', '##.##', '#.#.#', '#.#.#', '#...#', '#...#', '#...#'],
  N: ['#...#', '#...#', '##..#', '#.#.#', '#..##', '#...#', '#...#'],
  O: ['.###.', '#...#', '#...#', '#...#', '#...#', '#...#', '.###.'],
  P: ['####.', '#...#', '#...#', '####.', '#....', '#....', '#....'],
  Q: ['.###.', '#...#', '#...#', '#...#', '#.#.#', '#..#.', '.##.#'],
  R: ['####.', '#...#', '#...#', '####.', '#.#..', '#..#.', '#...#'],
  S: ['.####', '#....', '#....', '.###.', '....#', '....#', '####.'],
  T: ['#####', '..#..', '..#..', '..#..', '..#..', '..#..', '..#..'],
  U: ['#...#', '#...#', '#...#', '#...#', '#...#', '#...#', '.###.'],
  V: ['#...#', '#...#', '#...#', '#...#', '#...#', '.#.#.', '..#..'],
  W: ['#...#', '#...#', '#...#', '#.#.#', '#.#.#', '#.#.#', '.#.#.'],
  X: ['#...#', '#...#', '.#.#.', '..#..', '.#.#.', '#...#', '#...#'],
  Y: ['#...#', '#...#', '.#.#.', '..#..', '..#..', '..#..', '..#..'],
  Z: ['#####', '....#', '...#.', '..#..', '.#...', '#....', '#####'],
  0: ['.###.', '#...#', '#..##', '#.#.#', '##..#', '#...#', '.###.'],
  1: ['..#..', '.##..', '..#..', '..#..', '..#..', '..#..', '.###.'],
  2: ['.###.', '#...#', '....#', '...#.', '..#..', '.#...', '#####'],
  3: ['####.', '....#', '....#', '.###.', '....#', '....#', '####.'],
  4: ['...#.', '..##.', '.#.#.', '#..#.', '#####', '...#.', '...#.'],
  5: ['#####', '#....', '####.', '....#', '....#', '#...#', '.###.'],
  6: ['.###.', '#....', '#....', '####.', '#...#', '#...#', '.###.'],
  7: ['#####', '....#', '...#.', '..#..', '.#...', '.#...', '.#...'],
  8: ['.###.', '#...#', '#...#', '.###.', '#...#', '#...#', '.###.'],
  9: ['.###.', '#...#', '#...#', '.####', '....#', '....#', '.###.'],
  ' ': ['...', '...', '...', '...', '...', '...', '...'],
  '!': ['..#..', '..#..', '..#..', '..#..', '..#..', '.....', '..#..'],
  '?': ['.###.', '#...#', '....#', '...#.', '..#..', '.....', '..#..'],
  '.': ['.....', '.....', '.....', '.....', '.....', '.....', '..#..'],
  '-': ['.....', '.....', '.....', '#####', '.....', '.....', '.....'],
  '♥': ['.....', '.#.#.', '#####', '#####', '.###.', '..#..', '.....'],
};

// Text -> array of row strings ("#" = ink), 1 blank column between letters.
function rasterizeText(text) {
  const rows = Array(7).fill('');
  for (const ch of text.toUpperCase()) {
    const glyph = FONT[ch] || FONT['?'];
    for (let r = 0; r < 7; r++) rows[r] += glyph[r] + '.';
  }
  return rows;
}

// Free-form ASCII art: G = green (waiting), B = blue (receiving), any other
// non-space, non-"." character = the chosen ink colour ("#").
function rasterizeArt(art) {
  return art.replace(/\r/g, '').split('\n')
    .map((line) => line.replace(/[gG]/g, 'G').replace(/[bB]/g, 'B').replace(/[^ .GB]/g, '#').replace(/ /g, '.'))
    .filter((line, i, all) => line.length || i < all.length - 1);
}

// Plans are kept here by id. The client only gets each segment's start column;
// the server keeps each segment's length, so it decides how long to hold a request.
// The client picks the ms-per-column right before drawing (to fill the overview
// strip exactly) and sends it as ?u= on each request.
const plans = new Map();
let nextPlanId = 1;

function buildPlan({ text, art, grid, rows, vscale, ink }) {
  ink = ['W', 'R', 'WR'].includes(ink) ? ink : 'W';
  rows = Math.min(MAX_ROWS, Math.max(1, Number(rows) || 23));
  if (Array.isArray(grid) && grid.length) {
    grid = grid.map((r) => String(r).replace(/[^#]/g, '.'));        // already rasterized by the browser
  } else if (art && art.trim()) {
    grid = rasterizeArt(art);
  } else {
    const scale = Math.min(5, Math.max(1, Number(vscale) || 2));    // each font row drawn this many times
    grid = rasterizeText(text || 'HELLO').flatMap((row) => Array(scale).fill(row));
  }
  if (grid.length > MAX_ROWS) throw new Error(`Art is ${grid.length} rows tall; max is ${MAX_ROWS}.`);

  // Each run of one colour = one request. Its colour is decided by when the
  // server sends the response headers:
  //   W  (green, "waiting")   headers held back until the end of the run
  //   R  (blue, "receiving")  headers sent at once, body finished at the end
  //   WR (two-tone)           headers sent halfway through the run
  const lens = [];
  const kinds = [];
  const segments = [];
  const preview = [];
  grid.forEach((row, r) => {
    const out = row.replace(/[^.]/g, '.').split('');
    for (let c = 0; c < row.length; ) {
      const ch = row[c];
      if (ch === '.') { c++; continue; }
      let e = c; while (row[e] === ch) e++;
      const kind = ch === 'G' ? 'W' : ch === 'B' ? 'R' : ink;
      const len = e - c;
      const waitCols = kind === 'W' ? len : kind === 'R' ? 0 : Math.ceil(len / 2);
      for (let x = c; x < e; x++) out[x] = x - c < waitCols ? 'W' : 'R';
      segments.push({ id: lens.length, row: r, col: c });
      lens.push(len);
      kinds.push(waitCols);
      c = e;
    }
    preview.push(out.join(''));
  });
  grid = preview;
  const id = nextPlanId++;
  plans.set(id, { lens, waitCols: kinds });
  if (plans.size > 50) plans.delete(plans.keys().next().value);

  const lastInk = Math.max(0, ...segments.map((s) => s.col + lens[s.id]));
  return { id, rows: grid.length, cols: lastInk, rowBase: ROW_BASE, grid, segments };
}

const CORS = { 'Access-Control-Allow-Origin': '*', 'Timing-Allow-Origin': '*', 'Cache-Control': 'no-store' };

function handler(req, res) {
  const url = new URL(req.url, 'http://x');
  const port = req.socket.localPort;

  // Static files: any file in this folder (index.html, art.js, sw-demo.html, …).
  if (port === MAIN_PORT && req.method === 'GET' && url.pathname !== '/favicon.ico') {
    const rel = decodeURIComponent(url.pathname === '/' ? '/index.html' : url.pathname);
    const file = path.join(__dirname, path.normalize(rel));
    if (file.startsWith(__dirname + path.sep) && fs.existsSync(file) && fs.statSync(file).isFile()) {
      const types = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.json': 'application/json', '.png': 'image/png', '.svg': 'image/svg+xml' };
      const type = types[path.extname(file)] || 'application/octet-stream';
      res.writeHead(200, { 'Content-Type': `${type}; charset=utf-8`, 'Cache-Control': 'no-store' });
      return fs.createReadStream(file).pipe(res);
    }
  }

  if (port === MAIN_PORT && req.method === 'POST' && url.pathname === '/plan') {
    let body = '';
    req.on('data', (d) => (body += d));
    req.on('end', () => {
      try {
        const out = buildPlan(JSON.parse(body || '{}'));
        res.writeHead(200, { 'Content-Type': 'application/json', ...CORS });
        res.end(JSON.stringify(out));
      } catch (err) {
        res.writeHead(400, { 'Content-Type': 'text/plain', ...CORS });
        res.end(err.message);
      }
    });
    return;
  }

  // Warm-up: opens this row's connection so rows get assigned top-to-bottom.
  if (url.pathname === '/warm') {
    res.writeHead(200, { 'Content-Type': 'text/plain', ...CORS });
    return res.end('ok');
  }

  // A pixel run. The server knows each run's length and colour; the client
  // sends the ms per column (u), the measured round trip (rtt) and how late
  // this request left (late). The bar in DevTools lasts from when the browser
  // sends the request until the response ends, which is round trip + hold, so:
  //   hold = length × u - rtt - late
  // No shared clock is needed, so this works with the server on another machine.
  const m = url.pathname.match(/^\/seg\/(\d+)\/(\d+)$/);
  if (m) {
    const p = plans.get(Number(m[1])) || { lens: [], waitCols: [] };
    const i = Number(m[2]);
    const num = (k, d) => (Number.isFinite(Number(url.searchParams.get(k))) ? Number(url.searchParams.get(k)) : d);
    const unit = Math.min(5000, Math.max(1, num('u', 100)));
    const lag = Math.max(0, num('rtt', 0)) + Math.max(0, num('late', 0));
    const holdMs = Math.max(0, (p.lens[i] || 0) * unit - lag);
    const headersMs = Math.max(0, (p.waitCols[i] || 0) * unit - lag);
    const timers = [];
    const sendHeaders = () => {
      if (res.headersSent) return;
      res.writeHead(200, { 'Content-Type': 'text/plain', ...CORS });
      res.flushHeaders(); // from here on DevTools counts the bar as "receiving"
    };
    timers.push(setTimeout(sendHeaders, headersMs));
    timers.push(setTimeout(() => { sendHeaders(); res.end('#'); }, holdMs));
    req.on('close', () => { if (!res.writableEnded) timers.forEach(clearTimeout); });
    return;
  }

  if (url.pathname === '/favicon.ico') { res.writeHead(204); return res.end(); }
  res.writeHead(404, CORS);
  res.end('not found');
}

function listen(port) {
  const server = http.createServer(handler);
  // Keep idle connections alive for a long time: if Node closed one between
  // two runs on a row, Chrome would open a new connection = a new overview row.
  server.keepAliveTimeout = 10 * 60 * 1000;
  server.headersTimeout = server.keepAliveTimeout + 10_000;
  server.requestTimeout = 0;
  server.on('error', (err) => {
    console.error(`Port ${port}: ${err.message}. Try another range, e.g. PORT=9300 node server.js`);
    process.exit(1);
  });
  server.listen(port);
}

listen(MAIN_PORT);
for (let r = 0; r < MAX_ROWS; r++) listen(ROW_BASE + r);
console.log(`Open http://localhost:${MAIN_PORT}  (art rows on ports ${ROW_BASE}-${ROW_BASE + MAX_ROWS - 1})`);
