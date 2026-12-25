import { waitUntil } from '../lib/cdp.mjs';
import { click, clickAt, untilPage } from '../lib/pages.mjs';
import { CHESTS, startAtChests } from '../lib/pins.mjs';
import { backToGame, fixture, importRoute, openRoutePage, untilBar } from '../lib/routes.mjs';
import { closeHoyolabPopup, hoyolabPinScreen } from '../lib/webmap.mjs';

export const id = 'route-overlay-pins';
export const title = 'Tuyến phủ nằm dưới biểu tượng ghim: bấm ghim trên đường chặng khác vẫn mở ghim, kéo từ đường vẫn trượt bản đồ, bấm chỗ trống của đường/nhãn mới đổi chặng';
export const covers = ['web:gh-route-overview-hit', 'web:gh-route-sec-badge', 'web:gh-popup-navigate-btn'];
export const world = { session: 'sess_20261127_011306', account: {} };

async function getRouteState(app) {
  return (await app.http('GET', '/route')).body;
}

async function ensureS1(w) {
  if ((await getRouteState(w.app)).active_section !== 0) {
    await click(w.page, '#gh-route-bar .gh-route-btn.is-icon:first-of-type');
    await untilBar(w, 'S1/2');
  }
}

async function waitMapSettled(page, timeoutMs = 4000) {
  let prev = null;
  return waitUntil(async () => {
    const cur = await page.eval(`(() => {
      const m = window.__GH_BRIDGE__ && window.__GH_BRIDGE__.getContext && window.__GH_BRIDGE__.getContext().map;
      if (!m || (m._panAnim && m._panAnim._inProgress) || m._animatingZoom) return null;
      const c = m.getCenter();
      return { lat: c.lat, lng: c.lng, z: m.getZoom() };
    })()`);
    if (!cur) { prev = null; return null; }
    const still = prev
      && Math.abs(cur.lat - prev.lat) < 0.05
      && Math.abs(cur.lng - prev.lng) < 0.05
      && cur.z === prev.z;
    prev = cur;
    return still ? cur : null;
  }, timeoutMs, 60);
}

async function centerMax(page, p = { lat: -7225, lng: -5115 }) {
  await page.eval(`(() => {
    const ctx = window.__GH_BRIDGE__.getContext();
    const m = ctx.map;
    m.setView([${p.lat}, ${p.lng}], m.getMaxZoom(), { animate: false });
    if (ctx.ciLayer && typeof ctx.ciLayer._redraw === 'function') ctx.ciLayer._redraw(true);
    return m.getZoom();
  })()`);
  await waitMapSettled(page, 3000);
}

async function findClearOverviewPoint(page, secIdx) {
  return page.eval(`(() => {
    const ctx = window.__GH_BRIDGE__ && window.__GH_BRIDGE__.getContext && window.__GH_BRIDGE__.getContext();
    const map = ctx && ctx.map;
    const path = document.querySelector('#gh-tsp-route-svg .gh-route-overview-hit[data-sec-idx="${secIdx}"]');
    if (!map || !path || typeof path.getTotalLength !== 'function') return null;
    const ci = ctx.ciLayer;
    const mapEl = map.getContainer();
    const cr = mapEl.getBoundingClientRect();
    const len = path.getTotalLength();
    const ctm = path.getScreenCTM();
    if (!ctm || len <= 0) return null;
    const uiBlock = '#gh-route-bar,#gh-route-drawer,#gh-route-reset-menu,.filter-panel,.mhy-map__control,.leaflet-popup,.gt-popup-root,#gh-manual-loc-dock,#gh-manual-loc-banner';
    const fracs = [0.22, 0.78, 0.14, 0.86, 0.35, 0.65, 0.5, 0.08, 0.92, 0.28, 0.72];
    for (const frac of fracs) {
      const p = path.getPointAtLength(len * frac);
      const sx = ctm.a * p.x + ctm.c * p.y + ctm.e;
      const sy = ctm.b * p.x + ctm.d * p.y + ctm.f;
      if (sx < 80 || sy < 90 || sx > innerWidth - 80 || sy > innerHeight - 90) continue;
      const top = document.elementFromPoint(sx, sy);
      if (!top || top.closest(uiBlock)) continue;
      if (!(mapEl.contains(top) || top === mapEl)) continue;
      const cx = sx - cr.left;
      const cy = sy - cr.top;
      const hasPin = Boolean(ci && ci._markers && typeof ci._markers.search === 'function'
        && ci._markers.search({ minX: cx - 18, minY: cy - 6, maxX: cx + 18, maxY: cy + 36 })
          .some((item) => item && item.data && (!item.data.options || item.data.options.opacity !== 0)));
      if (!hasPin) return { x: sx, y: sy, frac };
    }
    return null;
  })()`);
}

async function waitStableBadgePoint(page, secIdx, timeoutMs = 4000) {
  let prev = null;
  return waitUntil(async () => {
    const cur = await page.eval(`(() => {
      const ctx = window.__GH_BRIDGE__ && window.__GH_BRIDGE__.getContext && window.__GH_BRIDGE__.getContext();
      const map = ctx && ctx.map;
      if (!map || (map._panAnim && map._panAnim._inProgress) || map._animatingZoom) return null;
      const badge = document.querySelector('#gh-tsp-route-svg .gh-route-sec-badge[data-sec-idx="${secIdx}"]');
      if (!badge) return null;
      const r = badge.getBoundingClientRect();
      if (!r.width || !r.height) return null;
      const x = r.x + r.width / 2;
      const y = r.y + r.height / 2;
      const top = document.elementFromPoint(x, y);
      const uiBlock = '#gh-route-bar,#gh-route-drawer,#gh-route-reset-menu,.filter-panel,.mhy-map__control,.leaflet-popup,.gt-popup-root,#gh-manual-loc-dock,#gh-manual-loc-banner';
      if (!top || top.closest(uiBlock)) return null;
      const c = map.getCenter();
      return { x, y, lat: c.lat, lng: c.lng, z: map.getZoom() };
    })()`);
    if (!cur) { prev = null; return null; }
    const still = prev
      && Math.hypot(cur.x - prev.x, cur.y - prev.y) < 1
      && Math.abs(cur.lat - prev.lat) < 0.05
      && Math.abs(cur.lng - prev.lng) < 0.05
      && cur.z === prev.z;
    prev = cur;
    return still ? { x: cur.x, y: cur.y } : null;
  }, timeoutMs, 80);
}

export async function run(w, t) {
  await startAtChests(w);
  const routePage = await openRoutePage(w, 'import');
  await importRoute(routePage, [fixture('pin_probe_route.ghroute.json')], 'Pin Probe');
  await backToGame(w, routePage);
  await untilBar(w, 'Pin Probe');
  await ensureS1(w);

  // Wait for S2 overview line to render over the two chest pins, then capture before/after photo.
  await centerMax(w.page);
  await untilPage(w.page, `(() => {
    const ctx = window.__GH_BRIDGE__ && window.__GH_BRIDGE__.getContext && window.__GH_BRIDGE__.getContext();
    const s = document.querySelector('#gh-tsp-route-svg .gh-route-overview-hit[data-sec-idx="1"]');
    return Boolean(ctx && ctx.ciLayer && ctx.ciLayer._markers && s);
  })()`, 5000, 'overview line and pins ready');
  // Allow one animation frame for canvas tiles/icons to settle cleanly for the comparison photo.
  await w.page.eval(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
  await t.photo('pins_on_route');

  const hostInfo = await w.page.eval(`(() => {
    const s = document.querySelector('#gh-tsp-route-svg');
    const ctx = window.__GH_BRIDGE__.getContext();
    const mp = ctx.map.getPanes().markerPane;
    const hp = s && s.parentNode;
    return {
      hostClass: hp ? hp.className : '',
      hostZ: hp ? Number(getComputedStyle(hp).zIndex) : NaN,
      markerZ: mp ? Number(getComputedStyle(mp).zIndex) : NaN,
      svgPe: s ? getComputedStyle(s).pointerEvents : '',
    };
  })()`);
  t.note('svg host', JSON.stringify(hostInfo));
  t.check('route SVG lives in overlayPane below markerPane so icons draw on top',
    hostInfo.hostClass.includes('leaflet-overlay-pane') && hostInfo.hostZ < hostInfo.markerZ,
    hostInfo);

  // 1. Clicking either chest on S2's overview line at dy=0,-10,-18 opens the pin popup and keeps S1.
  let openedCount = 0;
  let stayedS1Count = 0;
  const clickLog = [];
  for (const [name, pin] of Object.entries(CHESTS)) {
    for (const dy of [0, -10, -18]) {
      await ensureS1(w);
      await centerMax(w.page, pin);
      const pt = await hoyolabPinScreen(w.page, pin);
      const top = await w.page.eval(`(() => {
        const e = document.elementFromPoint(${pt.x}, ${pt.y + dy});
        return e && (e.tagName + '.' + (e.className.baseVal ?? e.className));
      })()`);
      await clickAt(w.page, pt.x, pt.y + dy);
      const opened = await waitUntil(
        () => w.page.eval(`(() => {
          const b = document.querySelector('#gh-popup-navigate-btn');
          return b && b.checkVisibility() ? b.dataset.ghPinId : null;
        })()`),
        2000,
        50,
      );
      const sec = (await getRouteState(w.app)).active_section;
      const gotExpected = String(opened || '') === String(pin.id);
      if (gotExpected) openedCount += 1;
      if (sec === 0) stayedS1Count += 1;
      clickLog.push({ name, dy, top, opened, expected: String(pin.id), section: sec + 1 });
      t.note(`${name} dy=${dy}`, `top=${top} opened=${opened} section=${sec + 1}`);
      if (opened) {
        await closeHoyolabPopup(w.page);
        await untilPage(w.page, `!document.querySelector('#gh-popup-navigate-btn')?.checkVisibility()`, 2000, 'popup closed');
      }
    }
  }
  t.check('all 6 clicks on pins lying on S2 overview line open the pin popup and keep S1 active',
    openedCount === 6 && stayedS1Count === 6,
    { openedCount, stayedS1Count, clickLog });

  // 2. Dragging with mouse down on S2 overview line pans the map and does not switch section.
  await ensureS1(w);
  await centerMax(w.page);
  const dragPt = await waitUntil(() => findClearOverviewPoint(w.page, 1), 3000, 60);
  if (!dragPt) throw new Error('no clear overview line point found for drag test');
  const beforeDrag = await w.page.eval(`(() => {
    const m = window.__GH_BRIDGE__.getContext().map;
    const c = m.getCenter();
    return { lat: c.lat, lng: c.lng };
  })()`);
  await w.page.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: dragPt.x, y: dragPt.y });
  await w.page.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: dragPt.x, y: dragPt.y, button: 'left', clickCount: 1 });
  for (let i = 1; i <= 6; i++) {
    await w.page.send('Input.dispatchMouseEvent', {
      type: 'mouseMoved',
      x: dragPt.x + (120 * i) / 6,
      y: dragPt.y + (60 * i) / 6,
      buttons: 1,
    });
  }
  await w.page.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: dragPt.x + 120, y: dragPt.y + 60, button: 'left', clickCount: 1 });
  await waitMapSettled(w.page, 3000);
  const dragMovedPx = await w.page.eval(`(() => {
    const m = window.__GH_BRIDGE__.getContext().map;
    const p0 = m.latLngToContainerPoint([${beforeDrag.lat}, ${beforeDrag.lng}]);
    const p1 = m.latLngToContainerPoint(m.getCenter());
    return Math.round(Math.hypot(p1.x - p0.x, p1.y - p0.y));
  })()`);
  const secAfterDrag = (await getRouteState(w.app)).active_section;
  t.check('dragging from an overview line pans the map and keeps S1 active',
    dragMovedPx > 30 && secAfterDrag === 0,
    { dragPt, dragMovedPx, section: secAfterDrag + 1 });

  // 3. Clicking an empty point on S2 overview line switches to S2.
  await centerMax(w.page);
  const linePt = await waitUntil(() => findClearOverviewPoint(w.page, 1), 3000, 60);
  if (!linePt) throw new Error('no clear overview line point found for section switch');
  await clickAt(w.page, linePt.x, linePt.y);
  await untilBar(w, 'S2/2');
  t.check('clicking an empty part of S2 overview line switches to S2',
    (await getRouteState(w.app)).active_section === 1,
    { linePt });

  // 4. Clicking S1 badge switches back to S1.
  const badgePt = await waitStableBadgePoint(w.page, 0, 4000);
  if (!badgePt) throw new Error('no clear settled point found on .gh-route-sec-badge[data-sec-idx="0"]');
  await clickAt(w.page, badgePt.x, badgePt.y);
  await untilBar(w, 'S1/2');
  t.check('clicking S1 overview badge switches back to S1',
    (await getRouteState(w.app)).active_section === 0,
    { badgePt });
}
