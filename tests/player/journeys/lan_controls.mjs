import { createHash } from 'node:crypto';
import { mkdir, writeFile } from 'node:fs/promises';
import { createServer, createConnection } from 'node:net';
import { join } from 'node:path';
import { waitUntil } from '../lib/cdp.mjs';
import { choose, click, type, untilPage } from '../lib/pages.mjs';
import { CHESTS, startAtChests, untilTargeted } from '../lib/pins.mjs';
import { backToGame, fixture, importRoute, openRoutePage, openTools, untilBar, untilRead, walk } from '../lib/routes.mjs';
import { closePopup, photographPopup } from '../lib/popup.mjs';

export const id = 'lan-controls';
export const title = 'Các nút còn lại trên trang điện thoại LAN: Theo dõi, Ngôn ngữ, Thu nhỏ, Bộ lọc, Tuyến đường, Hoàn tác, Đóng bảng tầng, Hủy khóa mục tiêu và Thử kết nối lại khi mất mạng';
export const covers = [
  'phone:btnFollow', 'phone:btnLang', 'phone:btnZoomOut', 'phone:filterToggleBtn',
  'phone:btnRouteHd', 'phone:btnUndoHd', 'phone:floorSheetClose',
  'phone:btnUnlockTarget', 'phone:connBannerRetry', 'lan:GET /api/icon_url',
];
export const world = { session: 'sess_20261127_011306', account: {} };

const TEST_ICON_URL = 'https://fastcdn.hoyoverse.com/static-resource-v2/gh-lan-icon-url-test.png';
const TEST_ICON_PNG = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==',
  'base64',
);

/** Minimal loopback TCP relay to simulate a real phone Wi-Fi drop without restarting the LAN server. */
function startWifiRelay(targetPort) {
  let dropped = false;
  const sockets = new Set();
  const server = createServer((client) => {
    if (dropped) { client.destroy(); return; }
    const upstream = createConnection({ host: '127.0.0.1', port: targetPort });
    sockets.add(client);
    sockets.add(upstream);
    client.pipe(upstream);
    upstream.pipe(client);
    const cleanup = () => {
      sockets.delete(client);
      sockets.delete(upstream);
      client.destroy();
      upstream.destroy();
    };
    client.on('error', cleanup);
    upstream.on('error', cleanup);
    client.on('close', cleanup);
    upstream.on('close', cleanup);
  });
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve({
    port: server.address().port,
    drop: () => { dropped = true; for (const s of [...sockets]) s.destroy(); },
    restore: () => { dropped = false; },
    close: () => { dropped = true; for (const s of [...sockets]) s.destroy(); server.close(); },
  })));
}

export async function run(w, t) {
  const { app } = w;
  await startAtChests(w);

  // Start LAN Companion in the popup and obtain its 6-digit PIN and local port.
  let popup = await openTools(w);
  await click(popup, '#btn-toggle-lan');
  await untilPage(popup, `!document.querySelector('#lan-details').hidden && /^\\d{6}$/.test(document.querySelector('#lan-pin-code').textContent.trim())`, 6000, 'LAN Companion started');
  const lanUi = await popup.eval(`({
    pin: document.querySelector('#lan-pin-code').textContent.trim(),
    url: document.querySelector('#lan-url-text').textContent.trim(),
  })`);
  await closePopup(w);

  const lanPort = Number(new URL(lanUi.url).port);
  const relay = await startWifiRelay(lanPort);
  const phone = await w.chrome.newPage();
  try {
    const tileZooms = new Set();
    const iconUrlResponses = [];
    await phone.send('Network.enable');
    phone.on((event, p) => {
      if (event === 'Network.requestWillBeSent') {
        const tile = new URL(p.request.url).pathname.match(/^\/api\/tile\/2\/(-?\d+)\//);
        if (tile) tileZooms.add(Number(tile[1]));
      } else if (event === 'Network.responseReceived') {
        const parsed = new URL(p.response.url);
        if (parsed.pathname === '/api/icon_url') {
          iconUrlResponses.push({
            url: parsed.searchParams.get('u') || '',
            status: p.response.status,
            mimeType: p.response.mimeType,
          });
        }
      }
    });
    await phone.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
    await phone.send('Emulation.setTouchEmulationEnabled', { enabled: true });
    await phone.send('Page.navigate', { url: `http://127.0.0.1:${relay.port}/` });
    await untilPage(phone, `Boolean(document.querySelector('#pin') && document.querySelector('#go'))`, 8000, 'LAN PIN login page');
    await type(phone, '#pin', lanUi.pin);
    await untilPage(phone, `location.pathname === '/companion' && document.querySelector('#statusDot.ok')`, 10000, 'LAN companion connected');
    await untilPage(phone, `/Lat:\\s*-?\\d+/.test(document.querySelector('#coordBadge').textContent)`, 8000, 'initial player coords on phone');

    // 1. Language selector (#btnLang): switch vi -> en -> vi and verify UI labels update.
    await choose(phone, '#btnLang', 'en');
    const enLabels = await untilPage(phone, `(() => {
      const f = document.querySelector('#btnFollow').textContent.trim();
      const flt = document.querySelector('#filterToggleBtn').textContent.trim();
      return /follow/i.test(f) && /filter/i.test(flt) ? { f, flt } : null;
    })()`, 4000, 'English labels on phone');
    t.check('#btnLang switches phone controls to English', Boolean(enLabels), enLabels);
    await choose(phone, '#btnLang', 'vi');
    const viLabels = await untilPage(phone, `(() => {
      const f = document.querySelector('#btnFollow').textContent.trim();
      const flt = document.querySelector('#filterToggleBtn').textContent.trim();
      return /theo dõi/i.test(f) && /bộ lọc/i.test(flt) ? { f, flt } : null;
    })()`, 4000, 'Vietnamese labels restored on phone');
    t.check('#btnLang switches phone controls back to Vietnamese', Boolean(viLabels), viLabels);

    // 2. Follow toggle (#btnFollow): turns active state OFF and back ON.
    t.check('#btnFollow starts active', await phone.eval(`document.querySelector('#btnFollow').classList.contains('active')`));
    await click(phone, '#btnFollow');
    const followOff = await phone.eval(`!document.querySelector('#btnFollow').classList.contains('active')`);
    await click(phone, '#btnFollow');
    const followOn = await phone.eval(`document.querySelector('#btnFollow').classList.contains('active')`);
    t.check('#btnFollow toggles follow mode off and back on', followOff && followOn, { followOff, followOn });

    // 3. Zoom out (#btnZoomOut): zoom in twice then zoom out three times and confirm canvas redraws.
    await click(phone, '#btnZoomIn');
    await click(phone, '#btnZoomIn');
    await phone.eval(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    const canvasZoomedIn = await phone.eval(`document.querySelector('#hdCanvas').toDataURL('image/png')`);
    await click(phone, '#btnZoomOut');
    await click(phone, '#btnZoomOut');
    await click(phone, '#btnZoomOut');
    const canvasChanged = await waitUntil(async () => {
      await phone.eval(`new Promise((r) => requestAnimationFrame(r))`);
      return (await phone.eval(`document.querySelector('#hdCanvas').toDataURL('image/png')`)) !== canvasZoomedIn;
    }, 3000, 60);
    const zoomedOut = await waitUntil(() => tileZooms.has(-1), 3000, 50);
    t.check('#btnZoomOut shrinks the rendered map and requests coarser tiles',
      Boolean(canvasChanged && zoomedOut && tileZooms.has(0)), [...tileZooms]);

    // 4. Filter toggle (#filterToggleBtn): opens category chip bar, toggles a chip, then closes it.
    await click(phone, '#filterToggleBtn');
    const chipsOpen = await untilPage(phone, `!document.querySelector('#chipsBar').hidden && document.querySelectorAll('#chipsBar .chip').length >= 1`, 4000, 'category chips bar open');
    const chipSel = '#chipsBar .chip:last-of-type';
    const chipBefore = await phone.eval(`document.querySelector(${JSON.stringify(chipSel)}).classList.contains('active')`);
    await click(phone, chipSel);
    const chipToggled = await phone.eval(`document.querySelector(${JSON.stringify(chipSel)}).classList.contains('active')`);
    await click(phone, chipSel);
    await click(phone, '#filterToggleBtn');
    const chipsClosed = await untilPage(phone, `document.querySelector('#chipsBar').hidden`, 3000, 'category chips bar closed');
    t.check('#filterToggleBtn opens/closes category chips and chips filter pins',
      Boolean(chipsOpen && chipsClosed) && chipToggled !== chipBefore, { chipBefore, chipToggled });

    // 5. Floor sheet close button (#floorSheetClose): open #floorSheet then dismiss it with #floorSheetClose.
    await click(phone, '#floorBadgeBtn');
    await untilPage(phone, `!document.querySelector('#floorSheet').hidden`, 3000, 'floor sheet open');
    await click(phone, '#floorSheetClose');
    const floorClosed = await untilPage(phone, `document.querySelector('#floorSheet').hidden`, 3000, 'floor sheet closed');
    t.check('#floorSheetClose closes the floor picker sheet', Boolean(floorClosed));

    // 6. Target lock cancel (#btnUnlockTarget): lock containers via Alt+E twice in-game, then unlock from phone footer.
    await app.desktop({ focus: 'game' });
    await app.press('alt+e');
    await app.press('alt+e');
    await untilTargeted(w, CHESTS.containers, true, 6000);
    await phone.send('Page.bringToFront');
    await untilPage(phone, `!document.querySelector('#btnUnlockTarget').hidden`, 6000, '#btnUnlockTarget visible on phone');
    await click(phone, '#btnUnlockTarget');
    await untilPage(phone, `document.querySelector('#btnUnlockTarget').hidden`, 4000, '#btnUnlockTarget hidden after click');
    await w.page.send('Page.bringToFront');
    await untilTargeted(w, CHESTS.shipment, false, 6000);
    const unlockedApp = await app.until((s) => s.nav && !s.nav.locked_target_id && !s.nav.user_locked_id && s.nav, 4000, 'app target unlocked');
    t.check('#btnUnlockTarget unlocks target on phone, web map and desktop HUD', !unlockedApp.locked_target_id && !unlockedApp.user_locked_id, unlockedApp);

    // 7. Undo button (#btnUndoHd): mark shipment chest via Alt+F, then undo it from the phone dock.
    await app.desktop({ focus: 'game' });
    await app.press('alt+f');
    const marked = await waitUntil(() => w.account.markedIds(2).includes(Number(CHESTS.shipment.id)), 8000, 80);
    t.check('precondition: Alt+F marked shipment chest on HoYoLAB', Boolean(marked), w.account.markedIds(2));
    await phone.send('Page.bringToFront');
    await click(phone, '#btnUndoHd');
    await w.page.send('Page.bringToFront');
    const undone = await waitUntil(() => !w.account.markedIds(2).includes(Number(CHESTS.shipment.id)), 8000, 80);
    t.check('#btnUndoHd unmarks the last marked pin on HoYoLAB', Boolean(undone), w.account.markedIds(2));

    // 8. Route button (#btnRouteHd): load Mora Line route, open route chips bar on phone, switch to S2, then stop route.
    const routePage = await openRoutePage(w, 'import');
    await importRoute(routePage, [fixture('mora_line.json')], 'Mora Line');
    await backToGame(w, routePage);
    await untilBar(w, 'Mora Line S1/2 0/3');

    await phone.send('Page.bringToFront');
    await untilPage(phone, `!document.querySelector('#btnRouteHd').hidden`, 6000, '#btnRouteHd visible with active route');
    await click(phone, '#btnRouteHd');
    const routeChips = await untilPage(phone, `!document.querySelector('#routeChipsBar').hidden && document.querySelectorAll('#routeChipsBar .chip').length >= 2`, 4000, 'route chips bar open');
    await click(phone, '#routeChipsBar .chip:nth-child(2)');
    const switchedToS2 = await waitUntil(async () => (await app.http('GET', '/route')).body.active_section === 1, 6000, 80);
    await app.desktop({ focus: 'game' });
    await walk(app, 110, 113, 2);
    const hudS2 = await untilRead(app, 'nav_hud', /S2\b/, 4000, 'HUD switched to S2 from phone');
    await phone.send('Page.bringToFront');
    await click(phone, '#btnRouteHd');
    const routeClosed = await untilPage(phone, `document.querySelector('#routeChipsBar').hidden`, 3000, 'route chips closed');
    t.check('#btnRouteHd opens route section chips and switches section in app & HUD',
      Boolean(routeChips && switchedToS2 && hudS2 && routeClosed));
    await app.press('alt+f7');

    // 9. Reconnect retry button (#connBannerRetry): drop the phone's Wi-Fi relay so WS disconnects,
    // wait for the offline banner + retry button, restore Wi-Fi, click Retry and verify live reconnect.
    relay.drop();
    const offline = await untilPage(phone, `!document.querySelector('#connBanner').hidden && !document.querySelector('#connBannerRetry').hidden`, 8000, 'offline banner and retry button');
    t.check('dropping network shows #connBanner and #connBannerRetry', offline);
    await photographPopup(phone, t.dir, 'phone_offline');

    relay.restore();
    const retryAt = Date.now();
    await click(phone, '#connBannerRetry');
    const reconnected = await untilPage(phone, `document.querySelector('#connBanner').hidden && document.querySelector('#statusDot.ok')`, 8000, 'phone reconnected after Retry');
    t.check('#connBannerRetry reconnects the phone WebSocket and clears the offline banner', Boolean(reconnected) && Date.now() - retryAt < 900, Date.now() - retryAt);

    // 10. Cached provider icon URL endpoint (GET /api/icon_url): seed local cache (zero live fetch),
    // push a label_id=0 category carrying an allowlisted URL, open the filter bar on the phone, and
    // verify both the rendered 1x1 PNG and auth/SSRF rejections.
    const iconDir = join(app.local, 'cache', 'lan_icons');
    const iconKey = createHash('sha256').update(TEST_ICON_URL).digest('hex').slice(0, 32);
    await mkdir(iconDir, { recursive: true });
    await writeFile(join(iconDir, `url_${iconKey}.img`), TEST_ICON_PNG);

    const stRes = await app.http('GET', '/status');
    const lat = Number(stRes.body?.last_sync?.lat ?? 0);
    const lng = Number(stRes.body?.last_sync?.lng ?? 0);
    const snapPayload = {
      map_id: 2,
      tab_id: 'lan-icon-url-e2e',
      tab_visible: true,
      tab_focused: true,
      user_initiated: true,
      provider_id: 'hoyolab',
      names: ['Icon URL Test'],
      icon_urls: [TEST_ICON_URL],
      categories: [{ id: 0, name: 'Icon URL Test', count: 1, icon_url: TEST_ICON_URL }],
      pins: [['999001', lat, lng, 0, null, false, 0, false, 0, 0, 0]],
    };
    const extPopup = await openTools(w);
    const snapRes = await extPopup.eval(`new Promise((resolve) => chrome.runtime.sendMessage(${JSON.stringify({
      kind: 'API_REQUEST',
      path: '/lan_pins',
      method: 'POST',
      body: snapPayload,
    })}, resolve))`);
    await closePopup(w);
    await phone.send('Page.bringToFront');
    t.check('precondition: /lan_pins accepted icon_url category snapshot',
      snapRes?.ok === true && snapRes?.data?.ok === true && snapRes?.data?.ignored_secondary_client !== true && Number(snapRes?.data?.rev) > 0,
      snapRes);

    await untilPage(phone, `document.querySelector('#filterToggleBtn') && !document.querySelector('#filterToggleBtn').disabled`, 3000, 'filter toggle ready');
    await click(phone, '#filterToggleBtn');
    const iconLoaded = await untilPage(phone, `(() => {
      const imgs = [...document.querySelectorAll('#chipsBar img')];
      const match = imgs.find((im) => (im.getAttribute('src') || '').includes('/api/icon_url'));
      return match && match.complete && match.naturalWidth === 1 && match.naturalHeight === 1
        ? { src: match.getAttribute('src'), w: match.naturalWidth, h: match.naturalHeight }
        : null;
    })()`, 5000, '/api/icon_url image loaded in phone chip bar');
    const okResp = iconUrlResponses.find((r) => r.url === TEST_ICON_URL && r.status === 200 && r.mimeType === 'image/png');
    t.check('GET /api/icon_url serves cached PNG to phone category chip', Boolean(iconLoaded && okResp), { iconLoaded, iconUrlResponses });
    await click(phone, '#filterToggleBtn');

    const token = await phone.eval(`new URL(location.href).searchParams.get('token') || ''`);
    const baseIconUrl = `http://127.0.0.1:${lanPort}/api/icon_url`;
    const noTok = await fetch(`${baseIconUrl}?u=${encodeURIComponent(TEST_ICON_URL)}`);
    const noUrl = await fetch(`${baseIconUrl}?token=${encodeURIComponent(token)}`);
    const badHost = await fetch(`${baseIconUrl}?u=${encodeURIComponent('https://evil.example/a.png')}&token=${encodeURIComponent(token)}`);
    t.check('GET /api/icon_url rejects missing token (401), missing u (400), and disallowed host (404)',
      noTok.status === 401 && noUrl.status === 400 && badHost.status === 404,
      { noTok: noTok.status, noUrl: noUrl.status, badHost: badHost.status });
  } finally {
    await phone.send('Page.close').catch((err) => void err);
    relay.close();
  }

  await w.page.send('Page.bringToFront');
  popup = await openTools(w);
  await click(popup, '#btn-toggle-lan');
  await untilPage(popup, `document.querySelector('#lan-details').hidden`, 5000, 'LAN Companion stopped');
  await closePopup(w);
}
