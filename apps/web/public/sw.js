// Service Worker streaming download adapter for Safari/Firefox ReadableStream fallback.
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (event) => event.waitUntil(self.clients.claim()));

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
  const url = new URL(event.request.url);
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
  }
});
