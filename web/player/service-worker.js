const buildId = "__PLAYER_BUILD_ID__";
const scope = new URL(self.registration.scope);
const cachePrefix = `qian-player:${encodeURIComponent(scope.href)}:`;
const cacheName = cachePrefix + buildId;
const index = new URL("index.html", scope);
const assets = new Set([
  "index.html",
  "styles.css",
  "app.js",
  "console.js",
  "cartridge.js",
  "runtime-worker.js",
  "catalog.json",
  "lantern.qbc",
  "lantern.qcart",
  "starfall.qbc",
  "starfall.qcart",
  "comet.qbc",
  "comet.qcart",
  "arcade-starter.qbc",
  "arcade-starter.qcart",
  "puzzle-starter.qbc",
  "puzzle-starter.qcart",
  "qian_wasm.wasm",
].map((path) => new URL(path, scope).href));

self.addEventListener("install", (event) => {
  event.waitUntil((async () => {
    const cache = await caches.open(cacheName);
    // addAll publishes the bundle only after every response succeeds.
    await cache.addAll(Array.from(assets, (url) => new Request(url, { cache: "reload" })));
  })());
});

self.addEventListener("activate", (event) => {
  event.waitUntil((async () => {
    const names = await caches.keys();
    await Promise.all(names
      .filter((name) => name.startsWith(cachePrefix) && name !== cacheName)
      .map((name) => caches.delete(name)));
    await self.clients.claim();
  })());
});

self.addEventListener("fetch", (event) => {
  const { request } = event;
  if (request.method !== "GET") return;
  const url = new URL(request.url);
  if (url.origin !== scope.origin) return;

  let key = url.href;
  if (request.mode === "navigate" && (url.pathname === scope.pathname || url.pathname === index.pathname)) {
    key = index.href;
  }
  if (!assets.has(key)) return;

  event.respondWith((async () => {
    const cache = await caches.open(cacheName);
    return (await cache.match(key)) ?? fetch(request);
  })());
});
