// HOS 동반 앱 서비스 워커.
//
// 역할은 **설치 가능하게 만드는 것과 껍데기 캐시**까지다. 푸시 알림은 쓰지 않는다 —
// 웹 푸시는 FCM/APNs를 거쳐야 해서 인터넷이 필요하고, HOS는 집 안에서 완결되는
// 쪽을 택했다. 제안은 앱을 열어둔 동안 폴링으로 받는다.
//
// ── 캐시 우선에서 네트워크 우선으로 바꾼 이유 ───────────────────────
// 전에는 캐시에 있으면 **영원히 그것**을 돌려줬다(캐시 우선, 재확인 없음).
// 캐시 이름도 고정이라, sw.js 자체가 바뀌지 않는 한 새 파일을 받을 길이 없었다.
//
// 그래서 실제로 이런 일이 났다: 아이패드에 앱을 설치한 뒤 화면 CSS 를 여러 번
// 고쳤는데 **설치된 앱에는 하나도 반영되지 않았다.** 고친 사람은 고쳤다고 믿고,
// 쓰는 사람은 그대로인 화면을 본다. 전시 중에 뭔가 고쳐야 할 때 가장 나쁜 모양이다.
//
// 이제는 **네트워크를 먼저** 보고, 집 서버가 없거나 느릴 때만 캐시로 간다.
// "집 서버가 꺼져 있어도 앱이 열린다"는 원래 목적은 그대로다 — 집 안에서는
// 왕복이 몇 ms 라 네트워크 우선이 느리지도 않다.

const CACHE = 'hos-app-v3';

// 집 서버를 이만큼 기다려 보고 안 오면 캐시로 간다.
// 짧아야 한다 — 서버가 죽었을 때 앱이 이 시간만큼 흰 화면으로 멈춘다.
const NET_TIMEOUT_MS = 2500;

// 앱 껍데기만 미리 받아둔다. 상태·제안 같은 건 절대 캐시하지 않는다 —
// 지난 상태를 보여주는 건 "지금 집이 어떤지"를 묻는 앱에서 최악이다.
const SHELL = [
  '/app.html',
  '/app-mobile.css',
  '/app-mobile.js',
  '/wake-gate.js',
  '/wake-speech.js',
  '/icons/icon-192.png',
  '/icons/icon-512.png',
  '/manifest.webmanifest',
];

self.addEventListener('install', (e) => {
  e.waitUntil(
    caches.open(CACHE).then((c) => c.addAll(SHELL)).then(() => self.skipWaiting())
  );
});

self.addEventListener('activate', (e) => {
  e.waitUntil(
    caches.keys()
      .then((keys) => Promise.all(keys.filter((k) => k !== CACHE).map((k) => caches.delete(k))))
      .then(() => self.clients.claim())
  );
});

self.addEventListener('fetch', (e) => {
  const url = new URL(e.request.url);

  // API는 절대 캐시하지 않는다. 캐시된 기기 상태를 보여주면
  // "불이 켜져 있다"고 해놓고 실제로는 꺼져 있는 일이 생긴다.
  if (url.pathname.startsWith('/api/')) return;
  if (e.request.method !== 'GET') return;

  e.respondWith((async () => {
    // 캐시는 미리 꺼내 둔다. 네트워크가 실패한 뒤에 찾으면 그만큼 더 늦는다.
    const cached = await caches.match(e.request);
    try {
      const res = await Promise.race([
        fetch(e.request),
        new Promise((_, reject) =>
          setTimeout(() => reject(new Error('집 서버가 늦습니다')), NET_TIMEOUT_MS)
        ),
      ]);
      if (res && res.ok && url.origin === self.location.origin) {
        const copy = res.clone();
        caches.open(CACHE).then((c) => c.put(e.request, copy));
      }
      return res;
    } catch (err) {
      // 집 서버가 꺼져 있거나 느리다 — 가지고 있던 껍데기로 연다.
      if (cached) return cached;
      throw err;
    }
  })());
});
