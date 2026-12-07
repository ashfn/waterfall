// Service worker that fakes slow responses so each request's bar in the
// DevTools Network waterfall has a chosen shape.
//
// URL format: /__wf/<headersAt>/<downloadMs>/<label>
//   headersAt   absolute time (epoch ms) to send the response headers; until then
//               the bar shows the "Waiting" phase (green). Absolute, so rows that
//               started a few ms late still line up.
//   downloadMs  how long to keep streaming the body ("Content Download" phase, blue)
//   label       what shows in the Name column

self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (e) => e.waitUntil(self.clients.claim()));

self.addEventListener('fetch', (event) => {
  const url = new URL(event.request.url);
  const m = url.pathname.match(/\/__wf\/(\d+)\/(\d+)\/[^/]*$/);
  if (!m) return; // everything else goes to the network as normal

  const headersAt = Number(m[1]);
  const downloadMs = Number(m[2]);

  event.respondWith(
    new Promise((resolve) => {
      setTimeout(() => {
        resolve(
          new Response(slowBody(downloadMs), {
            headers: { 'Content-Type': 'text/plain', 'Cache-Control': 'no-store' },
          })
        );
      }, Math.max(0, headersAt - Date.now()));
    })
  );
});

// A body that trickles out one byte every ~10ms for `ms` milliseconds, then ends.
function slowBody(ms) {
  const enc = new TextEncoder();
  return new ReadableStream({
    start(controller) {
      controller.enqueue(enc.encode('#'));
      if (ms <= 0) return controller.close();
      const t0 = Date.now();
      const tick = () => {
        if (Date.now() - t0 >= ms) return controller.close();
        controller.enqueue(enc.encode('#'));
        setTimeout(tick, 10);
      };
      setTimeout(tick, 10);
    },
  });
}
