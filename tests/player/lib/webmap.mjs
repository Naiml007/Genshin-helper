// Shared helpers for journeys that interact directly with the web map UI (HoYoLAB and AppSample):
// dragging the map, clicking pins on canvas, verifying HUD guidance, checking non-overlapping UI.
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { waitUntil } from './cdp.mjs';
import { click, clickAt, untilPage } from './pages.mjs';
import { bearing, compass, metresTo, turn } from './pins.mjs';
import { decodePngRgb } from './png.mjs';
import { openConnected, pick, popupIsOpen } from './popup.mjs';
import { untilLeadsTo } from './routes.mjs';

/**
 * Drags the Leaflet map smoothly by `(dx, dy)` pixels over ~180 ms (real human drag: >100 ms & >20 px
 * so `page_main.js`'s drag-unpin guard triggers and Leaflet pans cleanly).
 */
export async function dragMap(tab, dx = 280, dy = 160, { startX = null, startY = null } = {}) {
  const box = await tab.eval(`(() => {
    const el = document.querySelector('.leaflet-container');
    if (!el) return null;
    const r = el.getBoundingClientRect();
    return { x: r.x, y: r.y, w: r.width, h: r.height };
  })()`);
  if (!box) throw new Error('no .leaflet-container on page');
  const x0 = startX ?? Math.round(box.x + box.w * 0.56);
  const y0 = startY ?? Math.round(box.y + box.h * 0.52);
  await tab.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: x0, y: y0 });
  await tab.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: x0, y: y0, button: 'left', buttons: 1, clickCount: 1 });
  const steps = 10;
  for (let i = 1; i <= steps; i++) {
    await tab.eval(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    const x = Math.round(x0 + (dx * i) / steps);
    const y = Math.round(y0 + (dy * i) / steps);
    await tab.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y, button: 'left', buttons: 1 });
  }
  await tab.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: x0 + dx, y: y0 + dy, button: 'left', buttons: 0, clickCount: 1 });
}

/** Screen coordinates of a canonical HoYoLAB `(lat, lng)` pin on the HoYoLAB Leaflet canvas. */
export function hoyolabPinScreen(tab, pin) {
  return tab.eval(`(() => {
    const map = window.__GH_BRIDGE__ && window.__GH_BRIDGE__.getContext().map;
    if (!map) return null;
    const box = map.getContainer().getBoundingClientRect();
    const p = map.latLngToContainerPoint([${pin.lat}, ${pin.lng}]);
    return { x: box.x + p.x, y: box.y + p.y, inView: p.x > 60 && p.x < box.width - 60 && p.y > 80 && p.y < box.height - 80 };
  })()`);
}

/** Clicks a HoYoLAB pin on the map canvas with the mouse until its pin popup opens. */
export async function clickHoyolabPin(tab, pin, timeoutMs = 8000) {
  const deadline = Date.now() + timeoutMs;
  const offsets = [-18, -10, -24, 0];
  let attempt = 0;
  while (Date.now() < deadline) {
    const pt = await hoyolabPinScreen(tab, pin);
    if (!pt) throw new Error('HoYoLAB map not ready');
    if (!pt.inView) throw new Error('pin outside HoYoLAB viewport');
    const dy = offsets[attempt % offsets.length];
    attempt += 1;
    await clickAt(tab, pt.x, pt.y + dy);
    const opened = await waitUntil(async () => tab.eval(`(() => {
      const pop = document.querySelector('.map-popup, .expand-popup, .leaflet-popup:not(.leaflet-popup-pane)');
      const btn = document.querySelector('#gh-popup-navigate-btn');
      if (!pop || !btn || !btn.checkVisibility()) return null;
      return { id: btn.dataset.ghPinId || '', text: btn.textContent.trim() };
    })()`), 1600, 50);
    if (opened && (!pin.id || opened.id === String(pin.id))) return opened;
  }
  throw new Error(`clicking HoYoLAB pin ${pin.id} did not open its popup with #gh-popup-navigate-btn`);
}

/** Checks that the Mini-HUD leads to `pin` (metres and compass direction match `playerPos`). */
export async function checkHudLeadsTo(w, t, pin, what, getPlayer = null) {
  const readPlayer = getPlayer || (async () => (await w.web()).player);
  let m;
  let player;
  let real;
  for (const end = Date.now() + 6000; ;) {
    m = await untilLeadsTo(w.app, '', 3000);
    player = await readPlayer();
    real = player ? metresTo(player, pin) : NaN;
    if (Number.isFinite(real) && Math.abs(m - real) <= 2.0) break;
    if (Date.now() > end) break;
  }
  t.check(`HUD shows metres to ${what}`, Number.isFinite(real) && Math.abs(m - real) <= 2.0, { shown: m, real: Number(real.toFixed(1)) });
  let seen;
  let want;
  for (const end = Date.now() + 6000; ;) {
    seen = await compass(w, t.dir);
    player = await readPlayer();
    want = player ? bearing(player, pin) : NaN;
    if (Number.isFinite(want) && turn(seen.degrees, want) <= 18) break;
    if (Date.now() > end) break;
  }
  t.check(`HUD compass points to ${what}`, Number.isFinite(want) && turn(seen.degrees, want) <= 18, { seen, want: Number(want.toFixed(1)) });
}

/** Switches provider in popup and opens (or focuses) that map tab; returns CDP session for new tab when `urlMatch` is set. */
export async function openProviderMap(w, providerId, urlMatch) {
  const popup = await openConnected(w);
  await pick(popup, '#select-map-provider', providerId);
  await click(popup, '#btn-open-map');
  await waitUntil(async () => !(await popupIsOpen(w)), 5000, 30);
  if (!urlMatch) return null;
  const target = await waitUntil(
    async () => (await w.chrome.browser.send('Target.getTargets')).targetInfos.find((x) => x.type === 'page' && urlMatch.test(x.url)),
    10000,
    60,
  );
  if (!target) throw new Error(`opening ${providerId} map created no tab matching ${urlMatch}`);
  const { sessionId } = await w.chrome.browser.send('Target.attachToTarget', { targetId: target.targetId, flatten: true });
  const tab = w.chrome.browser.session(sessionId);
  await tab.send('Page.enable');
  await tab.send('Runtime.enable');
  await tab.send('Page.bringToFront');
  return tab;
}

/**
 * Checks whether any visible Genshin-Helper control on HoYoLAB overlaps HoYoLAB's own controls.
 * Returns `{ ghCount, nativeCount, overlaps }`.
 */
export function checkHoyolabRectOverlaps(tab) {
  return tab.eval(`(() => {
    const visibleRect = (el) => {
      if (!el || !el.isConnected) return null;
      const st = getComputedStyle(el);
      if (st.display === 'none' || st.visibility === 'hidden' || Number(st.opacity) === 0) return null;
      const r = el.getBoundingClientRect();
      if (r.width < 4 || r.height < 4) return null;
      if (r.right <= 0 || r.bottom <= 0 || r.left >= innerWidth || r.top >= innerHeight) return null;
      return { x: Math.round(r.left), y: Math.round(r.top), r: Math.round(r.right), b: Math.round(r.bottom), w: Math.round(r.width), h: Math.round(r.height) };
    };
    const labelOf = (el) => (el.id ? '#' + el.id : ('.' + [...el.classList].slice(0, 2).join('.')));
    const ghSel = '#gh-recenter-btn, #gh-manual-loc-btn, #gh-manual-lock-badge, #gh-focus-clear-btn, #gh-target-lock-pill, #gh-route-bar';
    const ghEls = [...document.querySelectorAll(ghSel)].map((el) => ({ name: labelOf(el), rect: visibleRect(el) })).filter((x) => x.rect);
    const nativeSel = [
      '.altitude-switch', '.waypoint-switch', '.filter-panel__fold', '.map-locations__btn',
      '.leaflet-control-zoomslider-in', '.leaflet-control-zoomslider-out', '.mhy-map__action-btn', '.bbs-qr',
      '.map-zoom', '.map-zoom-control', '[class*="zoom-control"]', '[class*="map-control"]',
      '.filter-panel__toggle', '.filter-panel__collapse', '[class*="filter-panel__switch"]',
      '.map-header', '.bbs-header', '#underground-elevator', '.underground-elevator',
      '.map-tool-bar', '.tool-bar', '[class*="map-tools"]', '.mhy-map-tool'
    ].join(', ');
    const nativeEls = [...document.querySelectorAll(nativeSel)]
      .filter((el) => !el.closest('[id^="gh-"]'))
      .map((el) => ({ name: labelOf(el), rect: visibleRect(el) }))
      .filter((x) => x.rect);
    const overlaps = [];
    for (const g of ghEls) {
      for (const n of nativeEls) {
        const ix = Math.max(0, Math.min(g.rect.r, n.rect.r) - Math.max(g.rect.x, n.rect.x));
        const iy = Math.max(0, Math.min(g.rect.b, n.rect.b) - Math.max(g.rect.y, n.rect.y));
        if (ix > 2 && iy > 2) overlaps.push({ gh: g.name, ghRect: g.rect, native: n.name, nativeRect: n.rect, ix, iy });
      }
    }
    return { gh: ghEls, native: nativeEls, overlaps };
  })()`);
}

/** Closes any open HoYoLAB map popup cleanly via its close button or Escape. */
export async function closeHoyolabPopup(tab) {
  const has = await tab.eval(`Boolean(document.querySelector('.map-popup, .expand-popup, .leaflet-popup:not(.leaflet-popup-pane)'))`);
  if (!has) return;
  const closeSel = '.map-popup__close, .leaflet-popup-close-button, .expand-popup__close';
  if (await tab.eval(`Boolean(document.querySelector(${JSON.stringify(closeSel)}))`)) {
    await click(tab, closeSel).catch((err) => void err);
  }
  await tab.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
  await tab.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
  await untilPage(tab, `!document.querySelector('#gh-popup-navigate-btn')`, 3000, 'popup closed').catch((err) => void err);
}


/**
 * How a control looks on the page: a screenshot of its box plus `pad` px around it, taken with the
 * mouse resting on `parkOn` so no hover look is mixed in. Kept as `<dir>/<name>.png` when `dir` is set.
 */
export async function controlPixels(tab, sel, { parkOn, dir = null, name = '', pad = 3, scale = 1 } = {}) {
  const rect = (s) => tab.eval(`(() => {
    const e = document.querySelector(${JSON.stringify(s)});
    if (!e) return null;
    const b = e.getBoundingClientRect();
    return { x: b.x, y: b.y, w: b.width, h: b.height };
  })()`);
  if (parkOn) {
    const p = await rect(parkOn);
    if (!p) throw new Error(`no ${parkOn} to rest the mouse on`);
    await tab.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: p.x + p.w / 2, y: p.y + p.h / 2 });
  }
  await tab.eval(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
  const r = await rect(sel);
  if (!r) throw new Error(`no ${sel} on the page`);
  const clip = { x: Math.max(0, r.x - pad), y: Math.max(0, r.y - pad), width: r.w + 2 * pad, height: r.h + 2 * pad, scale };
  const { data } = await tab.send('Page.captureScreenshot', { format: 'png', clip });
  const png = Buffer.from(data, 'base64');
  if (dir) writeFileSync(join(dir, `${name}.png`), png);
  return { box: { w: Math.round(r.w), h: Math.round(r.h) }, img: decodePngRgb(png) };
}

/** Share (0..1) of pixels that clearly differ between two pictures, over the area they share. */
export function pixelsDiffer(a, b) {
  const w = Math.min(a.width, b.width);
  const h = Math.min(a.height, b.height);
  let n = 0;
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const p = (y * a.width + x) * a.bpp;
      const q = (y * b.width + x) * b.bpp;
      if (Math.abs(a.data[p] - b.data[q]) + Math.abs(a.data[p + 1] - b.data[q + 1]) + Math.abs(a.data[p + 2] - b.data[q + 2]) > 60) n += 1;
    }
  }
  return w * h ? n / (w * h) : 0;
}
