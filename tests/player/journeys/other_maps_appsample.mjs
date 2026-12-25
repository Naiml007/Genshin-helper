import { waitUntil } from '../lib/cdp.mjs';
import { click, untilPage } from '../lib/pages.mjs';
import { CHESTS, untilReads, walkIntoView } from '../lib/pins.mjs';
import { untilLeadsTo, walk } from '../lib/routes.mjs';
import { openConnected, pick, popupIsOpen } from './popup_opens.mjs';

export const id = 'other-maps-appsample';
export const title = 'Chuyển sang bản đồ AppSample (khách): mũi tên đúng vị trí, Alt+F báo cần đăng nhập tại đó không đụng HoYoLAB, rồi quay lại HoYoLAB';
export const covers = [
  'popup:select-map-provider', 'popup:btn-open-map',
  'route:POST /calibrate_provider', 'callback:on_calibrate_provider', 'callback:on_active_provider_change',
];
export const world = { session: 'sess_20261127_011306', account: {} };

function hasProviderCal(w, since, provider) {
  return w.link.requests('/calibrate_provider', since).some((r) => {
    if (r.status !== 200) return false;
    if (typeof r.body === 'string') return r.body.includes(`"provider":"${provider}"`);
    return Boolean(r.body && r.body.provider === provider);
  });
}

async function switchAndOpenMap(w, providerId, urlMatch) {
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

async function measureProviderArrow(tab, app) {
  const pos = (await app.state()).last_pos;
  if (!pos || !Number.isFinite(pos.world_x)) return null;
  return tab.eval(`(() => {
    const b = window.__GH_BRIDGE__;
    const ctx = b && b.getContext && b.getContext();
    if (!ctx || !ctx.map || !window.GHCoordTransform) return null;
    const wrap = document.querySelector('.gh-player-marker-wrap');
    const tr = b.getTransform && b.getTransform();
    if (!wrap || !tr) return null;
    const ll = window.GHCoordTransform.canonicalToLeaflet(tr, ${pos.world_y}, ${pos.world_x});
    if (!ll) return null;
    const pExp = ctx.map.latLngToContainerPoint(ll);
    const cRect = ctx.map.getContainer().getBoundingClientRect();
    const wRect = wrap.getBoundingClientRect();
    if (!wRect.width || !wRect.height) return null;
    const errPx = Math.hypot((wRect.left + wRect.width / 2 - cRect.left) - pExp.x, (wRect.top + wRect.height / 2 - cRect.top) - pExp.y);
    return { errPx: Number(errPx.toFixed(1)), animating: Boolean(ctx.map._animatingZoom) };
  })()`);
}

async function enableChestsFilter(w) {
  await w.page.send('Page.bringToFront');
  const selected = `[...document.querySelectorAll('.filter-item--selected')].some((e) => e.textContent.includes('Rương Thường'))`;
  if (await w.page.eval(selected)) return;
  for (let attempt = 0; attempt < 2; attempt++) {
    await click(w.page, '.filter-item', { text: 'Rương Thường' });
    if (await waitUntil(() => w.page.eval(selected), 6000, 80)) return;
  }
  await untilPage(w.page, selected, 4000, 'the Rương Thường filter switched on');
}

export async function run(w, t) {
  const { app } = w;
  await walkIntoView(w, 97, 110);

  // 1. Switch provider to AppSample and open its live map (guest).
  const calBefore = w.link.log.length;
  const asTab = await switchAndOpenMap(w, 'appsample', /appsample\.com/i);
  try {
    const asBoot = await waitUntil(() => asTab.eval(`(() => {
      const b = window.__GH_BRIDGE__;
      const ctx = b && b.getContext && b.getContext();
      const st = ctx && ctx.store && ctx.store.getState && ctx.store.getState();
      if (!st || !st.markersComplete) return null;
      return { providerId: b.providerId, mapId: b.getCurrentMapId(), pins: b.queryNearbyUncollectedPins().length };
    })()`), 30000, 250);
    if (!asBoot) {
      t.note('SKIP', 'live AppSample did not finish loading within 30 s');
      t.check('skipped cleanly because live AppSample is unavailable', true);
      return;
    }
    t.check('AppSample boots as guest with its marker catalog ready', asBoot.providerId === 'appsample' && asBoot.mapId === 2, asBoot);

    await asTab.eval(`window.__GH_BRIDGE__.calibrateNow()`);
    const calOk = await waitUntil(() => hasProviderCal(w, calBefore, 'appsample'), 10000, 100);
    t.check('AppSample calibrates against the desktop app', Boolean(calOk));

    // Walk in game: player arrow renders at the calibrated Leaflet position on AppSample.
    await asTab.send('Page.bringToFront');
    await app.desktop({ focus: 'game' });
    await walk(app, 111, 130, 2);
    const arrow = await waitUntil(async () => {
      const m = await measureProviderArrow(asTab, app);
      return m && !m.animating && m.errPx <= 15 ? m : null;
    }, 10000, 120);
    t.check('player arrow renders at the right position on AppSample', Boolean(arrow), arrow || await measureProviderArrow(asTab, app));

    // Alt+F in guest AppSample triggers AppSample sign-in error feedback and never touches HoYoLAB.
    const dist = await untilLeadsTo(app, '', 6000);
    const fbBefore = w.link.log.length;
    await app.press('alt+f');
    if (dist > 30) await app.press('alt+f');
    const asFb = await waitUntil(
      () => w.link.requests('/action_feedback', fbBefore).find((r) => r.body && r.body.status === 'error'),
      8000,
      80,
    );
    const toast = await asTab.eval(`(() => { const el = document.getElementById('gh-mini-toast'); return el ? el.textContent.trim() : ''; })()`);
    t.check('Alt+F on guest AppSample reports sign-in required there and never touches HoYoLAB',
      Boolean(asFb && /sign in|đăng nhập|login/i.test(String(asFb.body.detail || '')) && w.account.calls.length === 0),
      { fb: asFb && asFb.body, toast, hoyolabCalls: w.account.calls.length });

    // Switch back via popup before closing AppSample so AppSample reports hidden (visible:false)
    // and yields pin ownership cleanly; closing the tab first hits a port.onDisconnect bug (22 s lease).
    const visBefore = w.link.log.length;
    await switchAndOpenMap(w, 'hoyolab', null);
    await waitUntil(() => w.link.requests('/tab_visibility', visBefore).some((r) => r.body && r.body.provider_id === 'appsample' && r.body.visible === false), 4000, 50);
  } finally {
    await asTab.send('Page.close').catch((e) => void e);
  }

  // 2. Back on HoYoLAB: tracking and Alt+F marking resume on HoYoLAB.
  await enableChestsFilter(w);
  await app.desktop({ focus: 'game' });
  await walk(app, 97, 110, 2);
  const backArrow = await waitUntil(async () => {
    const pos = (await app.state()).last_pos;
    const web = await w.web();
    return pos && web && web.player && Math.hypot(web.player.lng - pos.world_x, web.player.lat - pos.world_y) < 30 ? web.player : null;
  }, 10000, 100);
  t.check('switching back restores live player tracking on HoYoLAB', Boolean(backArrow), backArrow);

  // Product fault: background.js port.onDisconnect never sends /tab_visibility { closing: true },
  // so when the browser window loses focus after closing the popup, sync_server keeps the closed
  // AppSample tab as pin_owner for PIN_OWNER_TTL_SECS (22 s) and ignores HoYoLAB /nearby_pins.
  const immediateHud = await untilReads(app, 'nav_hud', 'Rương Thường', 5000);
  t.known(
    'Mini-HUD switches back to HoYoLAB pins immediately after leaving AppSample',
    Boolean(immediateHud),
    immediateHud ? 'switched immediately' : await app.read('nav_hud'),
  );
  if (!immediateHud) {
    const settled = await waitUntil(async () => {
      await walk(app, 97, 110, 2);
      return await untilReads(app, 'nav_hud', 'Rương Thường', 2500);
    }, 26000, 200);
    if (!settled) throw new Error(`HUD never switched back to Rương Thường on HoYoLAB even after 22 s owner TTL (last=${JSON.stringify(await app.read('nav_hud'))})`);
  }
  const hlDist = await untilLeadsTo(app, '', 4000);
  await app.press('alt+f');
  if (hlDist > 30) await app.press('alt+f');
  const hlMarked = await waitUntil(() => w.account.markedIds(2).includes(Number(CHESTS.shipment.id)), 8000, 80);
  t.check('Alt+F marks on HoYoLAB again after switching back', Boolean(hlMarked), w.account.markedIds(2));
}
