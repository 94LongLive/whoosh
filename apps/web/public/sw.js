// Service Worker: offline app-shell cache + ReadableStream download adapter.
const CACHE_NAME = 'whoosh-web-offline-v5';
const APP_SHELL_ASSETS = [
  '/',
  '/index.html',
  '/manifest.webmanifest',
  '/app-icon.png',
  '/apple-touch-icon.png',
  '/assets/glass/dev_phone.png',
  '/assets/glass/dev_laptop.png',
  '/assets/glass/dev_pc.png',
  '/assets/glass/empty_radar.png',
];

self.addEventListener('install', (event) => {
  event.waitUntil(
    caches
      .open(CACHE_NAME)
      .then((cache) => cache.addAll(APP_SHELL_ASSETS).catch(() => undefined))
      .then(() => self.skipWaiting()),
  );
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys.filter((k) => k !== CACHE_NAME).map((k) => caches.delete(k)),
        ),
      )
      .then(() => self.clients.claim()),
  );
});

const activeStreams = new Map();

self.addEventListener('message', (event) => {
  const { type, streamId, fileName, chunk, done } = event.data || {};
  if (type === 'OPEN_STREAM' && streamId) {
    let controllerRef;
    const stream = new ReadableStream({
      start(ctrl) {
        controllerRef = ctrl;
      },
    });
    activeStreams.set(streamId, { stream, controller: controllerRef, fileName });
  } else if (type === 'PUSH_CHUNK' && streamId) {
    const entry = activeStreams.get(streamId);
    if (entry?.controller && chunk) {
      entry.controller.enqueue(new Uint8Array(chunk));
    }
    if (done && entry?.controller) {
      entry.controller.close();
      activeStreams.delete(streamId);
    }
  }
});

self.addEventListener('fetch', (event) => {
  const req = event.request;
  if (req.method !== 'GET') return;
  const url = new URL(req.url);

  if (url.pathname.startsWith('/__whoosh_stream/download/')) {
    const streamId = url.pathname.split('/').pop();
    const entry = activeStreams.get(streamId);
    if (entry) {
      event.respondWith(
        new Response(entry.stream, {
          headers: {
            'Content-Type': 'application/octet-stream',
            'Content-Disposition': `attachment; filename="${encodeURIComponent(entry.fileName || 'whoosh-transfer.bin')}"`,
          },
        }),
      );
    }
    return;
  }

  // Never cache local signaling/hello probes or cross-origin requests.
  if (url.origin !== self.location.origin || url.pathname.startsWith('/v1/')) {
    return;
  }

  event.respondWith(
    fetch(req)
      .then((res) => {
        if (res && res.ok) {
          const copy = res.clone();
          caches
            .open(CACHE_NAME)
            .then((cache) => cache.put(req, copy))
            .catch(() => undefined);
        }
        return res;
      })
      .catch(async () => {
        const cached = await caches.match(req);
        if (cached) return cached;
        if (req.mode === 'navigate') {
          const fallback = await caches.match('/index.html');
          if (fallback) return fallback;
        }
        return new Response('Offline', { status: 503 });
      }),
  );
});
