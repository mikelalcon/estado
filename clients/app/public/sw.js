// Estado v2 Web PWA Service Worker (78.3)
// - App-shell precache + runtime asset cache
// - Stale-while-revalidate for safe, read-only GET /v1/* endpoints
// - NEVER caches /v1/auth/*, /v1/events/stream, or mutating requests (zero auth/token leaks)

const SHELL_CACHE = "estado-shell-v2";
const DATA_CACHE = "estado-data-v2";
const SHELL_ASSETS = ["/", "/index.html", "/manifest.webmanifest", "/icon.svg"];

self.addEventListener("install", (event) => {
  event.waitUntil(
    caches.open(SHELL_CACHE).then((cache) => cache.addAll(SHELL_ASSETS)).then(() => self.skipWaiting()),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys
            .filter((k) => k !== SHELL_CACHE && k !== DATA_CACHE)
            .map((k) => caches.delete(k)),
        ),
      )
      .then(() => self.clients.claim()),
  );
});

function isSafeCacheableApi(url) {
  if (!url.pathname.startsWith("/v1/")) return false;
  if (url.pathname.startsWith("/v1/auth/")) return false;
  if (url.pathname.startsWith("/v1/credentials")) return false;
  if (url.pathname.includes("/stream")) return false;
  return true;
}

self.addEventListener("fetch", (event) => {
  const req = event.request;
  if (req.method !== "GET") return;

  const url = new URL(req.url);
  if (url.origin !== self.location.origin) return;

  // Never intercept auth or SSE streams.
  if (url.pathname.startsWith("/v1/auth/") || url.pathname.includes("/stream")) {
    return;
  }

  // Stale-while-revalidate for safe read-only API GETs (only cache 200 OK).
  if (isSafeCacheableApi(url)) {
    event.respondWith(
      caches.open(DATA_CACHE).then(async (cache) => {
        const cached = await cache.match(req);
        const networkPromise = fetch(req)
          .then((res) => {
            if (res.ok && res.status === 200) {
              // Strip Set-Cookie before storing just in case.
              const headers = new Headers(res.headers);
              headers.delete("set-cookie");
              const safeRes = new Response(res.clone().body, {
                status: res.status,
                statusText: res.statusText,
                headers,
              });
              cache.put(req, safeRes);
            }
            return res;
          })
          .catch(() => cached);
        return cached || networkPromise;
      }),
    );
    return;
  }

  // App-shell & static assets: network-first for HTML navigations, cache-first for hashed assets.
  if (req.mode === "navigate") {
    event.respondWith(
      fetch(req).catch(() => caches.match("/index.html")),
    );
    return;
  }

  if (url.pathname.startsWith("/assets/") || SHELL_ASSETS.includes(url.pathname)) {
    event.respondWith(
      caches.open(SHELL_CACHE).then(async (cache) => {
        const cached = await cache.match(req);
        if (cached) return cached;
        const res = await fetch(req);
        if (res.ok) cache.put(req, res.clone());
        return res;
      }),
    );
  }
});
