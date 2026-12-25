import { waitUntil } from '../lib/cdp.mjs';
import { click, clickAt, untilPage } from '../lib/pages.mjs';
import { CHESTS, startAtChests, untilReads, untilTargeted, zoomIn } from '../lib/pins.mjs';
import { photographPopup } from '../lib/popup.mjs';
import { walk } from '../lib/routes.mjs';
import { checkHudLeadsTo, clickHoyolabPin, closeHoyolabPopup, dragMap, openProviderMap } from '../lib/webmap.mjs';

export const id = 'web-navigate';
export const title = 'Bấm ghim trên HoYoLAB và AppSample rồi bấm nút Dẫn đường trong popup: HUD chỉ đúng tên/mét/hướng, khóa tâm ngắm, nút đánh dấu vẫn dùng được, đổi ghim và hủy khóa từ web';
export const covers = [
  'web:gh-popup-navigate-btn', 'web:gh-lock-pill-cancel',
  'web:gh-lock-pill-name', 'web:gh-lock-label',
  'route:POST /nav_command', 'callback:on_nav_command',
];
export const world = { session: 'sess_20261127_011306', account: {} };

/** Clicks HoYoLAB's own single-pin mark/unmark button inside the open pin popup (never "Ghim Nhiều" or Navigate). */
async function clickHoyolabPopupMark(tab) {
  const clicked = await tab.eval(`(() => {
    const pops = [...document.querySelectorAll('.map-popup, .expand-popup, .leaflet-popup:not(.leaflet-popup-pane)')]
      .filter((el) => el.offsetWidth > 0 && el.offsetHeight > 0);
    const pop = pops.find((el) => el.querySelector('#gh-popup-navigate-btn')) || pops[0];
    if (!pop) return null;
    const btns = [...pop.querySelectorAll('.map-popup__btn, button, [role="button"], .gt-button-ys')].filter((el) => {
      if (el.id === 'gh-popup-navigate-btn' || el.disabled) return false;
      if (el.classList && el.classList.contains('map-popup__btn--batch')) return false;
      const r = el.getBoundingClientRect();
      if (r.width < 20 || r.height < 16) return false;
      const txt = (el.textContent || '').replace(/\\s+/g, ' ').trim();
      if (/nhiều|batch|multi/i.test(txt)) return false;
      return /^(đánh dấu|đã đánh dấu|ghim|đã ghim|hủy ghim|huỷ ghim|bỏ ghim|bỏ đánh dấu|mark|marked|unmark|found|not found)$/i.test(txt)
        || /đã đánh dấu|đã ghim|hủy ghim|huỷ ghim|bỏ ghim|marked|unmark/i.test(txt);
    });
    const b = btns[0];
    if (!b) return null;
    const r = b.getBoundingClientRect();
    return { x: r.x + r.width / 2, y: r.y + r.height / 2, text: b.textContent.trim() };
  })()`);
  if (!clicked) throw new Error('HoYoLAB pin popup mark button not found');
  await clickAt(tab, clicked.x, clicked.y);
  return clicked;
}

/** Picks two visible AppSample pins near the player so both sit inside the viewport and can be clicked by mouse. */
async function pickTwoAppSamplePins(asTab, playerPos) {
  return asTab.eval(`(() => {
    const b = window.__GH_BRIDGE__;
    const ctx = b && b.getContext && b.getContext();
    const tr = b && b.getTransform && b.getTransform();
    if (!ctx || !ctx.map || !tr || !window.GHCoordTransform) return null;
    const pins = b.queryNearbyUncollectedPins ? b.queryNearbyUncollectedPins() : [];
    const near = pins
      .filter((p) => p && Number.isFinite(p.lat) && Number.isFinite(p.lng))
      .map((p) => ({
        id: String(p.id),
        rawId: String(p.rawId || String(p.id).replace(/^appsample:/, '')),
        name: String(p.name || p.category || ''),
        lat: Number(p.lat),
        lng: Number(p.lng),
        dist: Math.hypot(p.lat - ${playerPos.lat}, p.lng - ${playerPos.lng}),
      }))
      .filter((p) => p.name === 'Cryoculus' && p.dist > 5 && p.dist < 600)
      .sort((a, b) => a.dist - b.dist);
    if (near.length < 2) return null;
    const first = near[0];
    const second = near.find((p) => Math.hypot(p.lat - first.lat, p.lng - first.lng) > 25) || near[1];
    return [first, second];
  })()`);
}

/** Clicks an AppSample marker on the map with the mouse until its info-window opens with #gh-popup-navigate-btn. */
async function clickAppSamplePin(asTab, pin, timeoutMs = 10000) {
  const deadline = Date.now() + timeoutMs;
  const offsets = [0, -14, -8, -22, 8];
  let attempt = 0;
  while (Date.now() < deadline) {
    const pt = await asTab.eval(`(() => {
      const b = window.__GH_BRIDGE__;
      const ctx = b && b.getContext && b.getContext();
      const tr = b && b.getTransform && b.getTransform();
      if (!ctx || !ctx.map || !tr) return null;
      const ll = window.GHCoordTransform.canonicalToLeaflet(tr, ${pin.lat}, ${pin.lng});
      if (!ll) return null;
      const box = ctx.map.getContainer().getBoundingClientRect();
      const p = ctx.map.latLngToContainerPoint(ll);
      const inView = p.x > 100 && p.x < box.width - 100 && p.y > 100 && p.y < box.height - 100;
      return { x: box.x + p.x, y: box.y + p.y, inView };
    })()`);
    if (!pt) throw new Error('AppSample map context unavailable');
    if (!pt.inView) throw new Error('pin outside AppSample viewport');
    const dy = offsets[attempt % offsets.length];
    attempt += 1;
    await clickAt(asTab, pt.x, pt.y + dy);
    const opened = await waitUntil(() => asTab.eval(`(() => {
      const win = document.querySelector('[data-testid="info-window"][data-marker-id]');
      const btn = win && win.querySelector('#gh-popup-navigate-btn');
      if (!win || !btn || !btn.checkVisibility()) return null;
      return { rawId: win.getAttribute('data-marker-id'), pinId: btn.dataset.ghPinId || '', text: btn.textContent.trim() };
    })()`), 1600, 50);
    if (opened && opened.rawId === pin.rawId) return opened;
  }
  throw new Error(`clicking AppSample pin ${pin.rawId} did not open its info-window with #gh-popup-navigate-btn`);
}

/** Waits until Leaflet's pan/zoom animation finishes and the map center/zoom stay still across two polls. */
async function waitMapStopped(tab, timeoutMs = 4000) {
  let prev = '';
  return waitUntil(async () => {
    const now = await tab.eval(`(() => {
      const b = window.__GH_BRIDGE__;
      const ctx = b && b.getContext && b.getContext();
      const m = ctx && ctx.map;
      if (!m || typeof m.getCenter !== 'function') return null;
      if ((m._panAnim && m._panAnim._inProgress) || m._animatingZoom) return null;
      const c = m.getCenter();
      return [c.lat.toFixed(2), c.lng.toFixed(2), m.getZoom()].join(',');
    })()`);
    const same = Boolean(now && now === prev);
    prev = now || '';
    return same;
  }, timeoutMs, 50);
}

/** Waits until any map pan/zoom animation has finished and `sel`'s bounding box and map center stop moving. */
async function waitRectStopped(tab, sel, timeoutMs = 3000) {
  let prev = '';
  return waitUntil(async () => {
    const now = await tab.eval(`(() => {
      const b = window.__GH_BRIDGE__;
      const ctx = b && b.getContext && b.getContext();
      const m = ctx && ctx.map;
      if (m && ((m._panAnim && m._panAnim._inProgress) || m._animatingZoom)) return null;
      const el = document.querySelector(${JSON.stringify(sel)});
      if (!el || !el.checkVisibility()) return null;
      const r = el.getBoundingClientRect();
      const c = m && typeof m.getCenter === 'function' ? m.getCenter() : null;
      const cStr = c ? [c.lat.toFixed(2), c.lng.toFixed(2)].join(',') : '';
      return [Math.round(r.x), Math.round(r.y), Math.round(r.width), Math.round(r.height), cStr].join(',');
    })()`);
    const same = Boolean(now && now === prev);
    prev = now || '';
    return same;
  }, timeoutMs, 60);
}

/**
 * When each step of a lock from the web became visible, in ms after the click: the extension's
 * request, the app's lock, the extension's next poll (it carries the lock event) and the page.
 */
async function lockTimeline(w, tab, since, clickedAt, pinId, timeoutMs) {
  const at = {};
  await waitUntil(async () => {
    if (at.request === undefined) {
      const r = w.link.requests('/nav_command', since).find((e) => e.body && e.body.action === 'lock_target');
      if (r) at.request = r.t - clickedAt;
    }
    if (at.app === undefined) {
      const nav = (await w.app.state()).nav;
      if (nav && (nav.locked_target_id === pinId || nav.user_locked_id === pinId)) at.app = Date.now() - clickedAt;
    }
    if (at.app !== undefined && at.poll === undefined) {
      const p = w.link.log.slice(since).find((e) => e.path.startsWith('/poll') && e.t - clickedAt >= at.app);
      if (p) at.poll = p.t - clickedAt;
    }
    if (!at.page) {
      const seen = await tab.eval(`(() => {
        const e = document.querySelector('.gh-target-reticle-wrap');
        const pill = document.querySelector('#gh-target-lock-pill.is-visible');
        return e && e.classList.contains('is-locked') && pill ? { id: e.dataset.targetId, pill: pill.textContent.trim() } : null;
      })()`);
      if (seen) at.page = { ...seen, ms: Date.now() - clickedAt };
    }
    return at.page;
  }, timeoutMs, 30);
  return at;
}

export async function run(w, t) {
  const { app } = w;
  await startAtChests(w);
  await zoomIn(w);
  await untilTargeted(w, CHESTS.shipment, false);

  // ---- Part 1: HoYoLAB map ----
  // Dismiss HoYoLAB's cookie consent banner when present so it cannot cover pin popups near the bottom.
  if (await w.page.eval(`Boolean(document.querySelector('.mihoyo-cookie-tips__button'))`)) {
    await click(w.page, '.mihoyo-cookie-tips__button').catch((err) => void err);
  }
  await app.desktop({ focus: 'browser', browser_open: true });
  await clickHoyolabPin(w.page, CHESTS.containers);
  const navReq1 = w.link.log.length;
  await click(w.page, '#gh-popup-navigate-btn');
  await waitUntil(() => w.link.requests('/nav_command', navReq1).some((r) => r.status === 200 && r.body && r.body.action === 'lock_target'), 5000, 40);
  // In headless Chromium `chrome.windows.onFocusChanged` reports WINDOW_ID_NONE, so background.js
  // clears `auto_switch` for unfocused windows; switch focus back to the game to read the HUD.
  await app.desktop({ focus: 'game' });

  await untilTargeted(w, CHESTS.containers, true, 6000);
  t.check('HoYoLAB: HUD names the locked chest', await untilReads(app, 'nav_hud', 'Rương Thường', 4000), await app.read('nav_hud'));
  await checkHudLeadsTo(w, t, CHESTS.containers, 'HoYoLAB locked chest (containers)');
  const pill1 = await untilPage(w.page, `(() => {
    const p = document.querySelector('#gh-target-lock-pill');
    const c = p && p.querySelector('.gh-lock-pill-cancel');
    return p && c && c.checkVisibility() ? p.textContent.trim() : null;
  })()`, 4000, 'HoYoLAB target lock pill');
  t.check('HoYoLAB: lock pill appears with cancel button and popup button switches to locked state',
    Boolean(pill1) && await w.page.eval(`document.querySelector('#gh-popup-navigate-btn').classList.contains('is-locked')`),
    pill1);
  await t.photo('hoyolab_locked');

  // HoYoLAB's own mark button inside the popup still works (mark then unmark to keep chests intact).
  await app.desktop({ focus: 'browser', browser_open: true });
  const markClick = await clickHoyolabPopupMark(w.page);
  const markedOk = await waitUntil(() => w.account.markedIds(2).includes(Number(CHESTS.containers.id)), 6000, 60);
  t.check('HoYoLAB: popup mark button still marks the pin on the account', Boolean(markedOk), { markClick, marked: w.account.markedIds(2) });
  await clickHoyolabPopupMark(w.page);
  const unmarkedOk = await waitUntil(() => !w.account.markedIds(2).includes(Number(CHESTS.containers.id)), 6000, 60);
  t.check('HoYoLAB: popup mark button unmarks it again', Boolean(unmarkedOk), w.account.markedIds(2));

  // Clicking the lock pill name centers HoYoLAB back onto the locked pin.
  await closeHoyolabPopup(w.page);
  await dragMap(w.page, 260, 140);
  const movedAwayHoyo = await waitUntil(async () => {
    const wb = await w.web();
    return wb && Math.hypot(wb.center.lat - CHESTS.containers.lat, wb.center.lng - CHESTS.containers.lng) > 40;
  }, 4000, 60);
  t.check('HoYoLAB: map can be dragged away from the locked pin', Boolean(movedAwayHoyo));
  await click(w.page, '#gh-target-lock-pill .gh-lock-pill-name');
  const focusedHoyo = await w.untilWeb(
    (wb) => Math.hypot(wb.center.lat - CHESTS.containers.lat, wb.center.lng - CHESTS.containers.lng) < 40,
    5000,
    'HoYoLAB map centered on locked pin',
  );
  t.check('HoYoLAB: clicking the lock pill pin name centers the map on the locked pin', Boolean(focusedHoyo), focusedHoyo && focusedHoyo.center);
  await waitMapStopped(w.page);

  // Choosing another pin on HoYoLAB switches the locked target.
  await clickHoyolabPin(w.page, CHESTS.shipment);
  await waitMapStopped(w.page);
  await waitRectStopped(w.page, '#gh-popup-navigate-btn');
  const navReq2 = w.link.log.length;
  await click(w.page, '#gh-popup-navigate-btn');
  const navReq2Ok = await waitUntil(() => w.link.requests('/nav_command', navReq2).some((r) => r.status === 200 && r.body && r.body.action === 'lock_target'), 5000, 40);
  t.check('HoYoLAB: clicking Navigate on second pin sends lock_target', Boolean(navReq2Ok), w.link.requests('/nav_command', navReq2));
  await app.desktop({ focus: 'game' });
  await untilTargeted(w, CHESTS.shipment, true, 6000);
  await checkHudLeadsTo(w, t, CHESTS.shipment, 'HoYoLAB switched pin (shipment)');

  // Cancel from the web lock pill unlocks the HUD and web reticle.
  await closeHoyolabPopup(w.page);
  const unlockReq = w.link.log.length;
  await click(w.page, '.gh-lock-pill-cancel');
  await waitUntil(() => w.link.requests('/nav_command', unlockReq).some((r) => r.status === 200 && r.body && r.body.action === 'unlock_target'), 5000, 40);
  await untilPage(w.page, `!document.querySelector('#gh-target-lock-pill')`, 4000, 'lock pill hidden');
  await untilTargeted(w, CHESTS.shipment, false, 6000);
  const afterUnlock = await app.until((s) => s.nav && !s.nav.locked_target_id && !s.nav.user_locked_id && s.nav, 4000, 'HUD target unlocked');
  t.check('HoYoLAB: cancel on web unlocks both web reticle and HUD', !afterUnlock.locked_target_id && !afterUnlock.user_locked_id, afterUnlock);

  // ---- Part 2: AppSample map ----
  const asTab = await openProviderMap(w, 'appsample', /appsample\.com/i);
  try {
    const asReady = await waitUntil(() => asTab.eval(`(() => {
      const b = window.__GH_BRIDGE__;
      const ctx = b && b.getContext && b.getContext();
      const st = ctx && ctx.store && ctx.store.getState && ctx.store.getState();
      return Boolean(st && st.markersComplete && b.queryNearbyUncollectedPins && b.queryNearbyUncollectedPins().length > 0);
    })()`), 30000, 200);
    if (!asReady) throw new Error('AppSample guest catalog did not load');
    await untilPage(asTab, 'window.__GH_BRIDGE__.getTransform()', 10000, 'automatic calibration');
    t.check('AppSample has a map transform for the current map', await asTab.eval('Boolean(window.__GH_BRIDGE__.getTransform())'));
    await asTab.send('Page.bringToFront');
    await app.desktop({ focus: 'game' });
    await walk(app, 111, 122, 2);

    const asPlayer = async () => {
      const p = (await app.state()).last_pos;
      return p && Number.isFinite(p.world_x) ? { lat: p.world_y, lng: p.world_x, camera_heading: p.camera_heading } : null;
    };
    const pos = await asPlayer();
    const pair = await pickTwoAppSamplePins(asTab, pos);
    t.check('AppSample: found two clickable visible pins near player', Boolean(pair && pair.length === 2), pair);
    if (!pair || pair.length < 2) return;

    // Click first AppSample pin -> Navigate -> HUD leads to it + reticle locked.
    await app.desktop({ focus: 'browser', browser_open: true });
    await asTab.send('Page.bringToFront');
    const zoom = 'window.__GH_BRIDGE__.getContext().map.getZoom()';
    while (await asTab.eval(zoom) < 15) {
      const level = await asTab.eval(zoom);
      const plus = await asTab.eval(`(() => {
        const b = [...document.querySelectorAll('button[aria-label="Zoom in"]')].find(e => e.checkVisibility());
        const r = b.getBoundingClientRect();
        return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
      })()`);
      await clickAt(asTab, plus.x, plus.y);
      await untilPage(asTab, `${zoom} > ${level} && !document.querySelector('.leaflet-zoom-anim')`, 2000, 'AppSample zoomed in');
    }
    await clickAppSamplePin(asTab, pair[0]);
    const asLock1 = w.link.log.length;
    const clickedAt = Date.now();
    await click(asTab, '#gh-popup-navigate-btn');
    await waitUntil(() => w.link.requests('/nav_command', asLock1).some((r) => r.status === 200 && r.body && r.body.action === 'lock_target'), 5000, 40);
    await app.desktop({ focus: 'game' });

    const lock1 = await lockTimeline(w, asTab, asLock1, clickedAt, pair[0].id, 5000);
    t.note('AppSample lock after the click, ms (request, app locked, next poll, page shows it)',
      [lock1.request, lock1.app, lock1.poll, lock1.page && lock1.page.ms].join(', '));
    t.check('AppSample: clicking Navigate locks reticle and shows lock pill', Boolean(lock1.page) && lock1.page.id === pair[0].id, { lock1, want: pair[0].id });
    const hudLocked1 = await app.until((s) => s.nav && (s.nav.locked_target_id === pair[0].id || s.nav.user_locked_id === pair[0].id) && s.nav, 6000, 'HUD locked on AppSample pin 1');
    t.check('AppSample: HUD locks onto the chosen AppSample pin', hudLocked1.target_id === pair[0].id && (hudLocked1.locked_target_id === pair[0].id || hudLocked1.user_locked_id === pair[0].id), hudLocked1);
    await checkHudLeadsTo(w, t, pair[0], 'AppSample first pin', asPlayer);

    // Check AppSample's own popup footer button (mark/sign-in) is uncovered and clickable alongside #gh-popup-navigate-btn.
    t.check('AppSample: the HUD names the locked Cryoculus', pair[0].name === 'Cryoculus' &&
      await untilReads(app, 'nav_hud', 'Băng Thần Đồng'), await app.read('nav_hud'));
    await photographPopup(asTab, t.dir, 'as_locked');
    const asNativeBtn = await asTab.eval(`(() => {
      const win = document.querySelector('[data-testid="info-window"][data-marker-id]');
      if (!win) return null;
      const nav = win.querySelector('#gh-popup-navigate-btn');
      const others = [...win.querySelectorAll('footer button, button')].filter((b) => b !== nav && b.checkVisibility());
      const nr = nav.getBoundingClientRect();
      const hit = others.find((b) => {
        if (!/Mark As Found/i.test(b.textContent)) return false;
        const r = b.getBoundingClientRect();
        const ix = Math.max(0, Math.min(nr.right, r.right) - Math.max(nr.left, r.left));
        const iy = Math.max(0, Math.min(nr.bottom, r.bottom) - Math.max(nr.top, r.top));
        return r.width > 16 && r.height > 16 && (ix * iy === 0);
      });
      return hit ? { text: hit.textContent.trim().slice(0, 40) } : null;
    })()`);
    t.check('AppSample: native popup button remains unobstructed next to Navigate button', Boolean(asNativeBtn), asNativeBtn);

    await click(asTab, '[data-testid="info-window"] button', { text: 'Mark As Found' });
    await photographPopup(asTab, t.dir, 'guest');
    t.check('AppSample guest sees a sign-in prompt when marking', await untilPage(asTab,
      "document.body.innerText.includes('Please sign in first') || document.body.innerText.includes('Sign in with Google')",
      3000, 'guest sign-in required'));
    // The "Please sign in first" toast comes at once; AppSample loads its sign-in dialog afterwards and
    // its backdrop then covers the whole page. A guest closes it with its X.
    const dialog = `[...document.querySelectorAll('[role="dialog"]')].find((d) => d.checkVisibility() && d.textContent.includes('Sign in with Google'))`;
    if (await waitUntil(() => asTab.eval(`Boolean(${dialog})`), 8000, 50)) {
      await click(asTab, '[role="dialog"] button[aria-label="Close"]');
      t.check('AppSample: the guest closes the sign-in dialog with its X and the page is usable again', await untilPage(asTab,
        `!(${dialog}) && ![...document.querySelectorAll('div.fixed.inset-0')].some((e) => e.checkVisibility())`, 3000, 'sign-in dialog closed'));
    }

    // Clicking the AppSample lock pill label centers the map back onto the locked pin.
    const asPinOffsetPx = (pin) => asTab.eval(`(() => {
      const b = window.__GH_BRIDGE__;
      const ctx = b && b.getContext && b.getContext();
      const tr = b && b.getTransform && b.getTransform();
      if (!ctx || !ctx.map || !tr) return null;
      const ll = window.GHCoordTransform.canonicalToLeaflet(tr, ${pin.lat}, ${pin.lng});
      if (!ll) return null;
      const box = ctx.map.getContainer().getBoundingClientRect();
      const p = ctx.map.latLngToContainerPoint(ll);
      return Math.hypot(p.x - box.width / 2, p.y - box.height / 2);
    })()`);
    await dragMap(asTab, 220, 120);
    const awayAs = await waitUntil(async () => (await asPinOffsetPx(pair[0])) > 80, 4000, 60);
    t.check('AppSample: map can be dragged away from the locked pin', Boolean(awayAs), await asPinOffsetPx(pair[0]));
    await click(asTab, '#gh-target-lock-pill .gh-lock-label');
    const focusedAs = await waitUntil(async () => (await asPinOffsetPx(pair[0])) < 45, 5000, 60);
    t.check('AppSample: clicking the lock pill label centers the map on the locked pin', Boolean(focusedAs), await asPinOffsetPx(pair[0]));
    await waitMapStopped(asTab);

    // Switch to second AppSample pin -> HUD & reticle switch.
    await app.desktop({ focus: 'browser', browser_open: true });
    await clickAppSamplePin(asTab, pair[1]);
    await waitMapStopped(asTab);
    await waitRectStopped(asTab, '#gh-popup-navigate-btn');
    const asLock2 = w.link.log.length;
    await click(asTab, '#gh-popup-navigate-btn');
    await waitUntil(() => w.link.requests('/nav_command', asLock2).some((r) => r.status === 200 && r.body && r.body.action === 'lock_target'), 5000, 40);
    await app.desktop({ focus: 'game' });
    const asRet2 = await untilPage(asTab, `(() => {
      const e = document.querySelector('.gh-target-reticle-wrap');
      return e && e.classList.contains('is-locked') && e.dataset.targetId === ${JSON.stringify(pair[1].id)} ? e.dataset.targetId : null;
    })()`, 5000, 'AppSample reticle switched to pin 2');
    t.check('AppSample: the HUD names the second Cryoculus', pair[1].name === 'Cryoculus' &&
      await untilReads(app, 'nav_hud', 'Băng Thần Đồng'), await app.read('nav_hud'));
    const hudLocked2 = await app.until((s) => s.nav && (s.nav.locked_target_id === pair[1].id || s.nav.user_locked_id === pair[1].id) && s.nav, 6000, 'HUD switched to AppSample pin 2');
    t.check('AppSample: choosing a second pin switches both reticle and HUD', asRet2 === pair[1].id && hudLocked2.target_id === pair[1].id, { asRet2, hudLocked2 });
    await checkHudLeadsTo(w, t, pair[1], 'AppSample second pin', asPlayer);

    // Cancel from AppSample's lock pill unlocks both AppSample and HUD.
    const asUnlock = w.link.log.length;
    await click(asTab, '#gh-target-lock-pill .gh-lock-pill-cancel');
    await waitUntil(() => w.link.requests('/nav_command', asUnlock).some((r) => r.status === 200 && r.body && r.body.action === 'unlock_target'), 5000, 40);
    await untilPage(asTab, `!document.querySelector('#gh-target-lock-pill.is-visible')`, 4000, 'AppSample lock pill hidden');
    await untilPage(asTab, "!document.querySelector('.gh-target-reticle-wrap.is-locked')", 4000, 'AppSample reticle unlocked');
    const asHudUnlocked = await app.until((s) => s.nav && !s.nav.locked_target_id && !s.nav.user_locked_id && s.nav, 4000, 'HUD unlocked from AppSample');
    t.check('AppSample: cancel on web unlocks the HUD and hides the lock pill', !asHudUnlocked.locked_target_id && !asHudUnlocked.user_locked_id, asHudUnlocked);
  } finally {
    await asTab.send('Page.close').catch((err) => void err);
  }
}
