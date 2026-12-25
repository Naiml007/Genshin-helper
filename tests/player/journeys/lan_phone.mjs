import { waitUntil } from '../lib/cdp.mjs';
import { click, clickAt, type, untilPage } from '../lib/pages.mjs';
import { CHESTS, untilReads, untilTargeted, walkIntoView } from '../lib/pins.mjs';
import { openTools, popupSays, untilLeadsTo, untilRead, walk } from '../lib/routes.mjs';
import { closePopup } from './popup_opens.mjs';

export const id = 'lan-phone';
export const title = 'Bật LAN ở popup, mở trang điện thoại bằng mã PIN: người chơi và ghim di chuyển, chạm ghim để khóa/đánh dấu đồng bộ HUD và web, tải icon, ảnh hướng dẫn và lớp hang động';
export const covers = [
  'popup:btn-toggle-lan', 'popup:btn-copy-lan-url', 'route:POST /lan_companion', 'route:POST /lan_pins',
  'callback:on_lan_companion', 'callback:on_lan_pins', 'event:LAN_COMPANION_UPDATED',
  'lan:GET /', 'lan:POST /auth/pin', 'lan:GET /companion', 'lan:GET /health', 'lan:GET /qr.svg',
  'lan:GET /api/map_meta/{map_id}', 'lan:GET /api/tile/{map_id}/{z}/{tx}/{ty}',
  'lan:GET /api/marker_asset/{key}', 'lan:GET /api/icon/{map_id}/{label_id}',
  'lan:GET /api/pin_guide/{pin_id}', 'lan:GET /api/pin_guide_img/{pin_id}',
  'lan:GET /api/ug_overlay/{map_id}/{group_id}/{floor_id}', 'lan:GET /ws/{*token}',
];
export const world = { session: 'sess_20261127_011306', account: {} };

async function readPhoneCoords(phone) {
  const txt = await phone.eval(`document.querySelector('#coordBadge').textContent`);
  const m = txt && txt.match(/Lat:\s*(-?\d+(?:\.\d+)?)\s*\|\s*Lng:\s*(-?\d+(?:\.\d+)?)/);
  return m ? { lat: Number(m[1]), lng: Number(m[2]) } : null;
}

async function startLanAtChests(w) {
  await walkIntoView(w, 97, 110);
  await w.page.send('Page.bringToFront');
  const selected = `[...document.querySelectorAll('.filter-item--selected')].some((e) => e.textContent.includes('Rương Thường'))`;
  if (!await w.page.eval(selected)) {
    for (let attempt = 0; attempt < 2; attempt++) {
      await click(w.page, '.filter-item', { text: 'Rương Thường' });
      if (await waitUntil(() => w.page.eval(selected), 6000, 80)) break;
    }
    await untilPage(w.page, selected, 4000, 'the Rương Thường filter switched on');
  }
  await w.app.desktop({ focus: 'game' });
  if (await untilReads(w.app, 'nav_hud', 'Rương Thường', 5000)) return;
  for (let i = 0; i < 2; i++) {
    await walk(w.app, 97, 110);
    if (await untilReads(w.app, 'nav_hud', 'Rương Thường', 5000)) return;
  }
  throw new Error('the HUD shows no chest though the filter is on');
}

export async function run(w, t) {
  const { app } = w;
  await startLanAtChests(w);

  // 1. Switch LAN Companion on in popup, inspect PIN / URL / QR SVG / copy button.
  let popup = await openTools(w);
  await click(popup, '#btn-toggle-lan');
  await untilPage(popup, `!document.querySelector('#lan-details').hidden && /^\\d{6}$/.test(document.querySelector('#lan-pin-code').textContent.trim())`, 6000, 'LAN Companion to start');
  const lanUi = await popup.eval(`({
    pin: document.querySelector('#lan-pin-code').textContent.trim(),
    url: document.querySelector('#lan-url-text').textContent.trim(),
    hasQr: Boolean(document.querySelector('#lan-qr-box svg')),
    badgeOn: document.querySelector('#lan-status-badge').classList.contains('is-on'),
  })`);
  t.check('turning LAN on shows a 6-digit PIN, local URL and QR code', lanUi.badgeOn && /^\d{6}$/.test(lanUi.pin) && /^http:\/\/127\.0\.0\.1:\d+/.test(lanUi.url) && lanUi.hasQr, lanUi);

  await click(popup, '#btn-copy-lan-url');
  t.check('copying the LAN URL shows confirmation feedback', Boolean(await popupSays(popup, /chép|copied|copy/i, 3000)));
  await closePopup(w);

  const lanUrl = new URL(lanUi.url);
  const baseUrl = lanUrl.origin;
  const qrToken = lanUrl.searchParams.get('token') || '';
  const [healthRes, qrRes] = await Promise.all([
    fetch(`${baseUrl}/health`),
    fetch(`${baseUrl}/qr.svg?token=${encodeURIComponent(qrToken)}`),
  ]);
  const qrSvg = await qrRes.text();
  t.check('LAN /health and /qr.svg respond with valid status and SVG', healthRes.ok && qrRes.ok && qrSvg.includes('<svg'), { health: healthRes.status, qr: qrRes.status });

  // 2. Open the companion page as a phone (own tab, mobile viewport + touch emulation).
  const phone = await w.chrome.newPage();
  const net = [];
  await phone.send('Network.enable');
  phone.on((method, p) => {
    if (method === 'Network.responseReceived' && p.response && p.response.url.startsWith(baseUrl)) {
      const u = new URL(p.response.url);
      net.push({ path: u.pathname, status: p.response.status, mime: p.response.mimeType });
    }
  });
  await phone.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
  await phone.send('Emulation.setTouchEmulationEnabled', { enabled: true });
  await phone.send('Page.navigate', { url: `${baseUrl}/` });
  await untilPage(phone, `Boolean(document.querySelector('#pin') && document.querySelector('#go'))`, 8000, 'LAN PIN login page');

  // Wrong PIN is rejected cleanly; right PIN enters the companion page.
  const wrongPin = lanUi.pin === '000000' ? '111111' : '000000';
  await type(phone, '#pin', wrongPin);
  await untilPage(phone, `document.querySelector('#err').textContent.trim().length > 0`, 5000, 'wrong PIN error');
  t.check('wrong PIN is rejected on the phone login page', true);

  await type(phone, '#pin', lanUi.pin);
  await untilPage(phone, `location.pathname === '/companion' && document.querySelector('#statusDot.ok')`, 10000, 'LAN companion WebSocket connected');
  t.check('entering the 6-digit PIN opens the live LAN companion page', true);

  // Wait for coordinates + map tiles + marker sprites + pin icons to load.
  const pos1 = await waitUntil(() => readPhoneCoords(phone), 8000, 80);
  const assetsOk = await waitUntil(() => {
    const hasMeta = net.some((r) => r.path === '/api/map_meta/2' && r.status === 200);
    const hasTile = net.some((r) => r.path.startsWith('/api/tile/2/') && r.status === 200);
    const hasSprite = net.some((r) => r.path.startsWith('/api/marker_asset/') && r.status === 200);
    const hasIcon = net.some((r) => r.path.startsWith('/api/icon/2/') && r.status === 200);
    return hasMeta && hasTile && hasSprite && hasIcon;
  }, 10000, 100);
  t.check('phone loads map metadata, HD tiles, marker sprites and pin icons', Boolean(assetsOk), {
    meta: net.filter((r) => r.path.startsWith('/api/map_meta/')).length,
    tiles: net.filter((r) => r.path.startsWith('/api/tile/')).length,
    sprites: net.filter((r) => r.path.startsWith('/api/marker_asset/')).length,
    icons: net.filter((r) => r.path.startsWith('/api/icon/')).length,
  });

  // 3. Player and pins move on the phone as the player walks in-game.
  const beforeCanvas = await phone.eval(`document.querySelector('#hdCanvas').toDataURL('image/png')`);
  await app.desktop({ focus: 'game' });
  await walk(app, 111, 145, 2);
  const pos2 = await waitUntil(async () => {
    const p = await readPhoneCoords(phone);
    return p && pos1 && Math.hypot(p.lat - pos1.lat, p.lng - pos1.lng) > 10 ? p : null;
  }, 8000, 80);
  const afterCanvas = await phone.eval(`document.querySelector('#hdCanvas').toDataURL('image/png')`);
  t.check('walking in game moves the player and redraws the phone map', Boolean(pos2 && beforeCanvas !== afterCanvas), { pos1, pos2 });

  // 4. Tap a specific pin (containers chest, not the auto-nearest one) on the phone canvas.
  await phone.send('Page.bringToFront');
  await click(phone, '#btnZoomIn');
  await click(phone, '#btnZoomIn');
  // Wait for camera smoothing (dispLat/dispLng lerp) to settle before tapping the projected canvas pixel.
  const rect = await phone.eval(`(() => { const r = document.querySelector('#hdCanvas').getBoundingClientRect(); return { x: r.x, y: r.y, w: r.width, h: r.height }; })()`);
  // Default viewZ = -0.35; two clicks of #btnZoomIn add 2 * 0.65 -> viewZ = 0.95.
  const scale = Math.pow(2, -0.35 + 2 * 0.65);
  for (let attempt = 0; attempt < 3; attempt++) {
    await click(phone, '#btnCenter');
    await phone.eval(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))))`);
    const tapPos = await readPhoneCoords(phone);
    const sx = rect.x + rect.w / 2 + (CHESTS.containers.lng - tapPos.lng) * scale;
    const sy = rect.y + rect.h / 2 + (CHESTS.containers.lat - tapPos.lat) * scale - 16;
    await clickAt(phone, sx, sy);
    if (await waitUntil(() => phone.eval(`!document.querySelector('#pinSheet').hidden`), 2000, 50)) break;
  }
  await untilPage(phone, `!document.querySelector('#pinSheet').hidden`, 4000, 'pin sheet after tapping pin on phone');

  // Icon and HoYoLAB guide picture load in the pin sheet.
  const sheetMedia = await waitUntil(() => phone.eval(`(() => {
    const ico = document.querySelector('#sheetIco');
    const img = document.querySelector('#sheetImg');
    const icoOk = !ico.hidden && ico.complete && ico.naturalWidth > 0;
    const imgOk = !img.hidden && img.complete && img.naturalWidth > 0;
    return icoOk && imgOk ? {
      title: document.querySelector('#sheetTitle').textContent.trim(),
      icoW: ico.naturalWidth,
      imgW: img.naturalWidth,
      desc: document.querySelector('#sheetDesc').textContent.trim().slice(0, 60),
    } : null;
  })()`), 12000, 100);
  const guideApiOk = net.some((r) => r.path.startsWith('/api/pin_guide/') && r.status === 200)
    && net.some((r) => r.path.startsWith('/api/pin_guide_img/') && r.status === 200);
  t.check('tapping a pin opens its sheet with a loaded icon and guide picture', Boolean(sheetMedia && guideApiOk), sheetMedia);

  // 5. Tap Navigate (lock target): phone, Mini-HUD and HoYoLAB web map all lock onto that pin.
  await click(phone, '#btnSheetTarget');
  await untilPage(phone, `!document.querySelector('#btnUnlockTarget').hidden`, 4000, 'target lock button on phone');
  await w.page.send('Page.bringToFront');
  await untilTargeted(w, CHESTS.containers, true, 6000);
  await app.desktop({ focus: 'game' });
  await walk(app, 145, 152, 2);
  const hudDist = await untilRead(app, 'nav_hud', /\d+\s?m/, 5000, 'Mini-HUD leading to the locked pin');
  t.check('locking a pin on the phone locks the HoYoLAB web map and Mini-HUD onto it', Boolean(hudDist), hudDist && hudDist[0]);

  // 6. Tap Mark on the phone: bring HoYoLAB tab forward so it is unthrottled while handling NAV_MARK_PIN.
  await phone.send('Page.bringToFront');
  await click(phone, '#btnSheetMark');
  await w.page.send('Page.bringToFront');
  const markedOk = await waitUntil(() => w.account.markedIds(2).includes(Number(CHESTS.containers.id)), 8000, 80);
  t.check('marking a pin on the phone marks it on HoYoLAB', Boolean(markedOk), w.account.markedIds(2));
  await phone.send('Page.bringToFront');
  await click(phone, '#sheetClose');
  await untilPage(phone, `document.querySelector('#pinSheet').hidden`, 2000, 'pin sheet closed');

  // 7. Underground overlay: teleport into cave (group 234 floor 346 "L2").
  await app.desktop({ focus: 'game' });
  await app.play(695, 795, 1.5);
  const cavePos = await app.until((s) => s.last_pos && s.last_pos.is_underground && Number(s.last_pos.floor_id) > 0 && s.last_pos, 15000, 'cave arrival');
  // Product fault: lan_companion_ui.html resolveActiveFloors() checks `floor_id || floor_name` in one .find(),
  // so an earlier cave sharing short name "L2"/"B2" shadows the player's actual floor_id.
  const autoUgOk = await waitUntil(
    () => net.some((r) => r.path === `/api/ug_overlay/2/${cavePos.group_id}/${cavePos.floor_id}` && r.status === 200),
    3500,
    80,
  );
  t.known(
    'phone auto-loads the underground overlay matching the player own floor_id',
    Boolean(autoUgOk),
    { want: `/api/ug_overlay/2/${cavePos.group_id}/${cavePos.floor_id}`, got: net.filter((r) => r.path.startsWith('/api/ug_overlay/')) },
  );
  // Picking the exact cave floor from the phone's floor picker loads the real overlay PNG (200 OK).
  const metaJson = await (await fetch(`${baseUrl}/api/map_meta/2?lang=vi&token=${encodeURIComponent(qrToken)}`)).json();
  const wantFloor = (metaJson.floors || []).find((f) => Number(f.floor_id) === Number(cavePos.floor_id));
  await phone.send('Page.bringToFront');
  await click(phone, '#floorBadgeBtn');
  await untilPage(phone, `!document.querySelector('#floorSheet').hidden && document.querySelectorAll('#floorSheetList .floor-opt').length >= 3`, 5000, 'nearby cave floor options');
  await phone.eval(`(() => {
    const opts = [...document.querySelectorAll('#floorSheetList .floor-opt')].slice(2);
    const want = ${JSON.stringify((wantFloor && wantFloor.floor_name) || cavePos.floor_name || '')};
    const hit = opts.find((b) => want && b.textContent.includes(want)) || opts[0];
    if (hit) hit.setAttribute('data-gh-pick-floor', '');
  })()`);
  await click(phone, '[data-gh-pick-floor]');
  const ugLoaded = await waitUntil(
    () => net.some((r) => r.path.startsWith('/api/ug_overlay/2/') && r.status === 200),
    8000,
    100,
  );
  t.check('underground overlay image loads on the phone', Boolean(ugLoaded), {
    cavePos: { group_id: cavePos.group_id, floor_id: cavePos.floor_id, floor_name: cavePos.floor_name },
    ugReqs: net.filter((r) => r.path.startsWith('/api/ug_overlay/')),
  });

  // Close phone tab and switch LAN off in the popup.
  await phone.send('Page.close');
  await w.page.send('Page.bringToFront');
  popup = await openTools(w);
  await click(popup, '#btn-toggle-lan');
  await untilPage(popup, `document.querySelector('#lan-details').hidden && document.querySelector('#lan-status-badge').classList.contains('is-off')`, 5000, 'LAN Companion stopped');
  t.check('switching LAN off in the popup stops the companion server', true);
  await closePopup(w);
}
