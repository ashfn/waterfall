// Paint a monochrome picture, then "Draw" saves it to localStorage and reloads.
// The reloaded page draws it in the DevTools Network overview once loading is
// done. Right after a reload is the best moment, because of how the strip works
// (NetworkOverview.ts in Chrome DevTools):
//
//  * Its x axis starts at the first request since navigation, and its right edge
//    is the first power of 1.25 ms that covers the last request. Drawing right
//    after load, with nothing else loading later, means the picture is the only
//    thing stretching the axis, and it can be timed to end at that edge.
//  * Each connection gets its own row, in the order first seen. The page's own
//    connection takes the top row; one warm-up request per art row then claims
//    the rest, top to bottom. The strip has room for about 11 rows at its normal
//    height; more wrap back to the top and draw over the others.
//  * Every stage of a request is drawn at least 10px wide, receiving (blue) last.
//    So the server sends headers at once, the bar is "receiving", and the blue
//    covers the tiny green "waiting" stage in front of it.
//
// Timing needs no shared clock, so the server can be on another machine: the
// warm-ups measure the round trip, and each request tells the server how late it
// left and the round trip, so the server knows how long to hold it.
//
// Painting makes no network requests, so nothing but the drawing ends up in the strip.

const $ = (id) => document.getElementById(id);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const KEY = 'waterfallPaint.v4';
const GAP_COLS = 2;     // blank columns between the warm-up dots and the picture
const FILL = 0.97;      // end at 97% of the strip's width, leaving room for lag
const MAX_ROWS = 10;
const MIN_UNIT = 25;    // fastest ms per column (raised automatically on slow links)
const INK = 'R';        // server: send headers at once → blue "receiving" bar
const COLOURS = { bg: '#16191c', ink: '#35c98a', hover: '#2a3a33', strip: '#4c8dff', warm: '#3a3f44' };

// ---------- picture state ----------

let art = load();
const history = [];

function load() {
  try {
    const a = JSON.parse(localStorage.getItem(KEY));
    if (a && Array.isArray(a.cells) && a.rows <= MAX_ROWS) return a;
  } catch {}
  return { rows: 10, cols: 32, cells: Array(10).fill('.'.repeat(32)) };
}
function save() { localStorage.setItem(KEY, JSON.stringify(art)); }
function snapshot() { history.push(JSON.stringify(art)); if (history.length > 100) history.shift(); }
function undo() { if (history.length) { art = JSON.parse(history.pop()); syncInputs(); save(); render(); } }

function resize(rows, cols) {
  art.cells = Array.from({ length: rows }, (_, r) => (art.cells[r] || '').padEnd(cols, '.').slice(0, cols));
  art.rows = rows; art.cols = cols;
}
const get = (r, c) => art.cells[r]?.[c] === '#';
function set(r, c, on) {
  if (r < 0 || c < 0 || r >= art.rows || c >= art.cols) return;
  const row = art.cells[r];
  art.cells[r] = row.slice(0, c) + (on ? '#' : '.') + row.slice(c + 1);
}
const inkCount = () => art.cells.join('').split('#').length - 1;
const countRuns = () => art.cells.reduce((n, row) => n + (row.match(/#+/g) || []).length, 0);

// ---------- rendering ----------

const paint = $('paint');
const g = paint.getContext('2d');
let cell = 20;          // cell width in CSS px, fitted to the page
let hover = null;       // [r, c] under the pointer
let drawing = false;

// Size a canvas for crisp drawing at the screen's pixel density.
function fit(canvas, w, h) {
  const dpr = devicePixelRatio || 1;
  canvas.style.width = w + 'px'; canvas.style.height = h + 'px';
  canvas.width = Math.round(w * dpr); canvas.height = Math.round(h * dpr);
  const ctx = canvas.getContext('2d');
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  return ctx;
}

function render() {
  const width = paint.parentElement.clientWidth;
  cell = Math.max(8, Math.min(28, Math.floor(width / art.cols)));
  const ch = Math.round(cell * 0.7);
  fit(paint, cell * art.cols, ch * art.rows);
  for (let r = 0; r < art.rows; r++)
    for (let c = 0; c < art.cols; c++) {
      const isHover = hover && hover[0] === r && hover[1] === c && !get(r, c);
      g.fillStyle = get(r, c) ? COLOURS.ink : isHover ? COLOURS.hover : COLOURS.bg;
      g.fillRect(c * cell + 1, r * ch + 1, cell - 2, ch - 2);
    }
  renderMini(width);
  if (!drawing) setStatus(inkCount() ? `${countRuns()} requests` : 'Nothing painted yet');
}

// Same picture at the strip's real proportions (3px rows), with the warm-up dots.
function renderMini(width) {
  const m = $('mini');
  const colW = Math.max(4, Math.floor(width / (art.cols + GAP_COLS + 1)));
  const mg = fit(m, (art.cols + GAP_COLS + 1) * colW, art.rows * 3 + 4);
  mg.fillStyle = COLOURS.bg; mg.fillRect(0, 0, m.width, m.height);
  mg.fillStyle = COLOURS.warm;
  for (let r = 0; r < art.rows; r++) mg.fillRect(2, r * 3 + 2, Math.min(colW, 10), 2);
  mg.fillStyle = COLOURS.strip;
  for (let r = 0; r < art.rows; r++)
    for (let c = 0; c < art.cols; c++)
      if (get(r, c)) mg.fillRect((c + GAP_COLS + 1) * colW, r * 3 + 2, colW, 2);
}

const setStatus = (text) => { $('status').textContent = text; };

// ---------- painting ----------

let stroke = null; // { on, r, c } while dragging
function cellAt(e) {
  const rect = paint.getBoundingClientRect();
  return [Math.floor(((e.clientY - rect.top) / rect.height) * art.rows), Math.floor(((e.clientX - rect.left) / rect.width) * art.cols)];
}
// Fill every cell on the line between two points, so fast drags leave no gaps.
function line(r0, c0, r1, c1, on) {
  const n = Math.max(Math.abs(r1 - r0), Math.abs(c1 - c0), 1);
  for (let i = 0; i <= n; i++) set(Math.round(r0 + ((r1 - r0) * i) / n), Math.round(c0 + ((c1 - c0) * i) / n), on);
}
paint.addEventListener('contextmenu', (e) => e.preventDefault());
paint.addEventListener('pointerdown', (e) => {
  const [r, c] = cellAt(e);
  if (r < 0 || c < 0 || r >= art.rows || c >= art.cols) return;
  paint.setPointerCapture(e.pointerId);
  snapshot();
  stroke = { on: e.button === 2 ? false : !get(r, c), r, c };
  set(r, c, stroke.on);
  render();
});
paint.addEventListener('pointermove', (e) => {
  const [r, c] = cellAt(e);
  if (!stroke) {
    if (!hover || hover[0] !== r || hover[1] !== c) { hover = [r, c]; render(); }
    return;
  }
  if (r === stroke.r && c === stroke.c) return;
  line(stroke.r, stroke.c, r, c, stroke.on);
  stroke.r = r; stroke.c = c;
  render();
});
paint.addEventListener('pointerleave', () => { hover = null; if (!stroke) render(); });
const endStroke = () => { if (stroke) { stroke = null; save(); } };
paint.addEventListener('pointerup', endStroke);
paint.addEventListener('pointercancel', endStroke);

// ---------- controls ----------

const clampInt = (v, lo, hi, d) => Math.min(hi, Math.max(lo, Math.round(Number(v)) || d));
function syncInputs() { $('rows').value = art.rows; $('cols').value = art.cols; }
syncInputs();
for (const id of ['rows', 'cols']) $(id).addEventListener('change', () => {
  snapshot();
  resize(clampInt($('rows').value, 1, MAX_ROWS, 10), clampInt($('cols').value, 4, 80, 32));
  syncInputs(); save(); render();
});
function clearArt() { snapshot(); art.cells = art.cells.map((r) => '.'.repeat(r.length)); save(); render(); }
function invertArt() { snapshot(); art.cells = art.cells.map((r) => r.replace(/./g, (ch) => (ch === '#' ? '.' : '#'))); save(); render(); }
// Draw = save and reload; the reloaded page does the drawing.
function drawNow() { save(); location.reload(); }

$('clear').onclick = clearArt;
$('invert').onclick = invertArt;
$('undo').onclick = undo;
$('draw').onclick = drawNow;
addEventListener('keydown', (e) => {
  if (e.target.tagName === 'INPUT') return;
  if ((e.metaKey || e.ctrlKey) && e.key === 'z') { e.preventDefault(); undo(); }
  else if (e.key === 'Enter') drawNow();
  else if (e.key === 'c') clearArt();
  else if (e.key === 'i') invertArt();
});
addEventListener('resize', render);

render();

// ---------- the drawing itself ----------

async function drawArt() {
  drawing = true;
  // The server keeps the run lengths and decides how long to hold each request.
  // This goes out while the page is still loading, on the page's own connection.
  const res = await fetch('/plan', { method: 'POST', body: JSON.stringify({ grid: art.cells, ink: INK, rows: 40 }) });
  if (!res.ok) throw new Error(await res.text());
  const p = await res.json();

  // Wait until the page and everything it loads are done, then a moment more
  // so the drawing doesn't overlap the page's own requests.
  if (document.readyState !== 'complete') await new Promise((r) => addEventListener('load', r, { once: true }));
  await sleep(50);

  const base = `${location.protocol}//${location.hostname}:`;
  const hit = (row, path) => fetch(`${base}${p.rowBase + row}${path}`, { cache: 'no-store' }).then((r) => r.text());

  // 1. Claim rows top to bottom with one warm-up each, timing every round trip.
  setStatus('Drawing…');
  const trips = [];
  for (let r = 0; r < p.rows; r++) {
    const t = performance.now();
    await hit(r, `/warm?r=${r}`);
    trips.push(performance.now() - t);
  }
  // First request on a connection also pays for connecting, so use the median.
  const rtt = trips.slice().sort((a, b) => a - b)[Math.floor(trips.length / 2)];
  const warmEnd = performance.now();

  // 2. ms per column: at least twice the round trip (a bar can't be shorter
  //    than one), and ending the last pixel just inside a power of 1.25 ms.
  const minUnit = Math.max(MIN_UNIT, rtt * 2);
  const cols = GAP_COLS + p.cols;
  let span = 1;
  while (FILL * span < warmEnd + cols * minUnit) span *= 1.25;
  const unit = (FILL * span - warmEnd) / cols;
  const artStart = warmEnd + GAP_COLS * unit;

  // 3. Each row sends its runs one after another on its own connection. A bar
  //    lasts round trip + hold, so the server holds (length - rtt - late).
  const byRow = Array.from({ length: p.rows }, () => []);
  for (const seg of p.segments) byRow[seg.row].push(seg);
  await Promise.all(byRow.map(async (segs, r) => {
    for (const seg of segs) {
      const planned = artStart + seg.col * unit;
      const wait = planned - performance.now();
      if (wait > 0) await sleep(wait);
      const late = Math.max(0, performance.now() - planned);
      await hit(r, `/seg/${p.id}/${seg.id}?u=${unit.toFixed(3)}&rtt=${rtt.toFixed(1)}&late=${late.toFixed(1)}`);
    }
  }));
  drawing = false;
  setStatus(`Drawn in ${(performance.now() / 1000).toFixed(1)}s · ${p.segments.length} requests · ` +
    `${unit.toFixed(0)} ms per column · ${rtt.toFixed(1)} ms round trip`);
}

// On every load: draw the saved picture if it has any ink. "Draw" just
// reloads; reloading yourself with DevTools open does the same.
if (inkCount()) drawArt().catch((err) => { drawing = false; setStatus('Error: ' + err.message); });
