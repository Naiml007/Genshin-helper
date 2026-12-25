import { waitUntil } from '../lib/cdp.mjs';
import { catchDownloads, click, clickAt, type, untilPage } from '../lib/pages.mjs';
import { walkIntoView } from '../lib/pins.mjs';
import { backToGame, fixture, importRoute, openRoutePage, untilBar, untilLeadsTo, untilNoRoute, untilRead, walk } from '../lib/routes.mjs';
import { controlPixels, pixelsDiffer } from '../lib/webmap.mjs';

export const id = 'web-route-bar';
export const title = 'Mọi nút trên thanh tuyến bản đồ (trước, sau, xem tuyến, về nhân vật, xuất, đặt lại chặng/toàn tuyến, dừng) và ngăn chặng (tìm, tick bật/tắt, chip, đặt lại chặng, xuất, đóng) đều đồng bộ HUD, app và bản đồ';
export const covers = [
  'web:gh-route-btn', 'web:gh-route-sec-btn', 'web:gh-reset-opt',
  'web:gh-route-overview-hit', 'web:gh-route-sec-badge',
  'web:gh-drawer-row', 'web:gh-drawer-chk', 'web:gh-drawer-reset', 'web:gh-drawer-close',
  'web:gh-drawer-search', 'web:gh-drawer-chip', 'web:gh-drawer-export',
];
export const world = { session: 'sess_20261127_012040', account: {} };

async function getRouteState(app) {
  const res = await app.http('GET', '/route');
  return res.body;
}

export async function run(w, t) {
  const downloads = await catchDownloads(w);
  const hijacks = [];
  const { targetInfos } = await w.chrome.browser.send('Target.getTargets');
  const mapTargetId = (targetInfos.find((x) => x.type === 'page' && x.url.includes('act.hoyolab.com')) || {}).targetId;
  await w.chrome.browser.send('Target.setDiscoverTargets', { discover: true });
  // HoYoLAB's body click listener intercepts bubbling <a download> clicks and calls window.open(blob, '_blank'),
  // leaving a stray child tab in headless CDP; close only that child tab and report the missing download via t.known.
  const offTarget = w.chrome.browser.on((method, p) => {
    if (method === 'Target.targetCreated' && p.targetInfo.type === 'page' && mapTargetId && p.targetInfo.openerId === mapTargetId) {
      w.chrome.browser.send('Target.attachToTarget', { targetId: p.targetInfo.targetId, flatten: true })
        .then(async ({ sessionId }) => {
          await w.chrome.browser.session(sessionId).send('Runtime.runIfWaitingForDebugger').catch((e) => void e);
          await w.chrome.browser.send('Target.closeTarget', { targetId: p.targetInfo.targetId }).catch((e) => void e);
        })
        .catch((e) => void e);
    }
  });
  const offPage = w.page.on((method, p) => {
    if (method === 'Page.windowOpen' && p.url) hijacks.push(p.url);
  });
  try {
    await runRouteBar(w, t, downloads, hijacks);
  } finally {
    offTarget();
    offPage();
  }
}

async function runRouteBar(w, t, downloads, hijacks) {
  const { app } = w;
  await walkIntoView(w, 120, 148);

  // Load 2-section Mora Line route via Route Hub so #gh-route-bar appears over the HoYoLAB map.
  const routePage = await openRoutePage(w, 'import');
  await importRoute(routePage, [fixture('mora_line.json')], 'Mora Line');
  await backToGame(w, routePage);
  await untilBar(w, 'Mora Line S1/2 0/3');
  await untilLeadsTo(app, 'Spot One');

  // 1. Next and Previous buttons on #gh-route-bar.
  await click(w.page, '#gh-route-bar .gh-route-btn.is-icon:last-of-type');
  await untilBar(w, 'S2/2 0/2');
  await untilRead(app, 'nav_hud', /S2\b/, 4000, 'HUD on S2 after Next');
  await untilLeadsTo(app, 'Spot Four');
  let st = await getRouteState(app);
  t.check('Next button moves map bar, HUD and app to S2/2', st.active_section === 1, { active_section: st.active_section });

  await click(w.page, '#gh-route-bar .gh-route-btn.is-icon:first-of-type');
  await untilBar(w, 'S1/2 0/3');
  await untilRead(app, 'nav_hud', /S[1l]\b/, 4000, 'HUD back on S1 after Previous');
  await untilLeadsTo(app, 'Spot One');
  st = await getRouteState(app);
  t.check('Previous button returns map bar, HUD and app to S1/2', st.active_section === 0, { active_section: st.active_section });

  // 2. View Route & Follow ("Về nhân vật") buttons.
  const webAtPlayer = await w.web();
  await click(w.page, '#gh-route-bar .gh-route-btn.is-primary');
  const inspecting = await untilPage(w.page, `Boolean(document.querySelector('#gh-route-bar .gh-route-btn.is-follow'))`, 4000, 'To Player button highlighted while inspecting route');
  t.check('View Route switches to inspecting mode and highlights To Player button', inspecting);

  await click(w.page, '#gh-route-bar .gh-route-btn.is-follow');
  await untilPage(w.page, `!document.querySelector('#gh-route-bar .gh-route-btn.is-follow')`, 4000, 'To Player button unhighlighted after re-attaching');
  const webReattached = await w.untilWeb(
    (wb) => wb.player && Math.hypot(wb.center.lat - wb.player.lat, wb.center.lng - wb.player.lng) < 40,
    5000,
    'map back on player after To Player click',
  );
  t.check('To Player re-attaches the map to the player', Boolean(webReattached), { before: webAtPlayer.center, after: webReattached && webReattached.center });

  // 3. Walk to finish 2/3 spots in S1 so section reset & drawer reset buttons become active.
  await app.desktop({ focus: 'game' });
  await walk(app, 149, 235, 1.5);
  await untilBar(w, 'S1/2 2/3');
  t.check('walking completes 2/3 spots of S1 on route bar', (await getRouteState(app)).section_done === 2);

  // 4. Section drawer (.gh-route-sec-btn): open, search, checkbox disable/enable, chips, section reset, export, close.
  await click(w.page, '#gh-route-bar .gh-route-sec-btn');
  await untilPage(w.page, `document.querySelectorAll('#gh-route-drawer .gh-drawer-row').length === 2`, 4000, 'route drawer with 2 sections');
  await t.photo('drawer_open');

  // Search box filters sections.
  await type(w.page, '#gh-route-drawer .gh-drawer-search', 's2');
  const s2Only = await untilPage(w.page, `document.querySelectorAll('#gh-route-drawer .gh-drawer-row').length === 1 && document.querySelector('#gh-route-drawer .gh-drawer-row').dataset.secIdx === '1'`, 3000, 'search matching only S2');
  await type(w.page, '#gh-route-drawer .gh-drawer-search', 'zzz-no-match');
  const emptyShown = await untilPage(w.page, `Boolean(document.querySelector('#gh-route-drawer .gh-drawer-empty'))`, 3000, 'empty drawer message');
  await type(w.page, '#gh-route-drawer .gh-drawer-search', '');
  await untilPage(w.page, `document.querySelectorAll('#gh-route-drawer .gh-drawer-row').length === 2`, 3000, 'all rows restored after clearing search');
  t.check('drawer search filters section rows and shows empty state on miss', Boolean(s2Only && emptyShown));

  // HoYoLAB's stylesheet strips native checkboxes, so the extension draws its own: the player must
  // see at a glance whether a section is on.
  const drawerChk = '#gh-route-drawer .gh-drawer-row[data-sec-idx="1"] .gh-drawer-chk';
  const drawerLooks = (name) => controlPixels(w.page, drawerChk, { parkOn: '#gh-route-drawer .gh-drawer-search', dir: t.dir, name });
  const chkOn = await drawerLooks('drawer_chk_on');

  const isSecEnabled = (state, idx) => Boolean(state && Array.isArray(state.sections_summary) && state.sections_summary[idx] && state.sections_summary[idx].enabled);

  // Uncheck S2 checkbox -> app disables S2 in sections_summary and drawer shows hint; re-check restores it.
  await click(w.page, drawerChk);
  const disabledHint = await untilPage(w.page, `!document.querySelector('#gh-route-drawer .gh-drawer-hint').hidden`, 4000, 'disabled section hint');
  t.check('S2 disabled', await waitUntil(async () => !isSecEnabled(await getRouteState(app), 1), 4000, 60));
  st = await getRouteState(app);
  t.check('unchecking a section disables it in app and shows drawer hint',
    Boolean(disabledHint) && !isSecEnabled(st, 1),
    { summary: st.sections_summary });
  await untilPage(w.page, `document.querySelector(${JSON.stringify(drawerChk)}).checked === false`, 2000, 'S2 box unchecked');
  const chkOff = await drawerLooks('drawer_chk_off');
  const drawerDiffer = pixelsDiffer(chkOn.img, chkOff.img);
  t.check('route drawer section checkbox looks clearly different checked and unchecked',
    chkOn.box.w >= 10 && chkOn.box.h >= 10 && drawerDiffer >= 0.15, { box: chkOn.box, differ: Number(drawerDiffer.toFixed(3)) });

  // Drawer chips: rapid All -> Active only back-to-back exercises last-choice-wins coalescing; then All restores S2.
  const chipsCount = await w.page.eval(`document.querySelectorAll('#gh-route-drawer .gh-drawer-chip').length`);
  t.check('drawer shows all 4 quick-action chips', chipsCount === 4, chipsCount);
  await click(w.page, '#gh-route-drawer .gh-drawer-chip:nth-child(2)'); // All
  await click(w.page, '#gh-route-drawer .gh-drawer-chip:nth-child(3)'); // Active only immediately (no wait between)
  t.check('rapid All then Active only leaves S2 disabled in app and drawer',
    await waitUntil(async () => !isSecEnabled(await getRouteState(app), 1), 4000, 60)
      && await untilPage(w.page, `document.querySelector(${JSON.stringify(drawerChk)}).checked === false`, 2000, 'S2 unchecked after rapid chips'));
  await click(w.page, '#gh-route-drawer .gh-drawer-chip:nth-child(2)'); // All again
  t.check('All restores S2', await waitUntil(async () => isSecEnabled(await getRouteState(app), 1), 4000, 60)
    && await untilPage(w.page, `document.querySelector(${JSON.stringify(drawerChk)}).checked === true`, 2000, 'S2 checked after All'));
  await click(w.page, '#gh-route-drawer .gh-drawer-chip:nth-child(1)'); // Fit all
  await untilPage(w.page, `(() => {
    const m = window.__GH_BRIDGE__ && window.__GH_BRIDGE__.getContext && window.__GH_BRIDGE__.getContext().map;
    const settled = m && !(m._panAnim && m._panAnim._inProgress) && !m._animatingZoom;
    return Boolean(settled && document.querySelector('#gh-route-bar .gh-route-btn.is-follow')
      && document.querySelector('.gh-route-sec-badge[data-sec-idx="1"]')
      && document.querySelector('.gh-route-overview-hit[data-sec-idx="1"]')
      && document.querySelector('.gh-tsp-stop'));
  })()`, 5000, 'both sections drawn and map settled in overview');
  const findOverviewHit = (secIdx) => w.page.eval(`(() => {
    const ctx = window.__GH_BRIDGE__ && window.__GH_BRIDGE__.getContext && window.__GH_BRIDGE__.getContext();
    const map = ctx && ctx.map;
    const path = document.querySelector('#gh-tsp-route-svg .gh-route-overview-hit[data-sec-idx="${secIdx}"]');
    if (!map || !path || typeof path.getTotalLength !== 'function') return { found: false, reason: 'missing' };
    const ci = ctx.ciLayer;
    const mapEl = map.getContainer();
    const cr = mapEl.getBoundingClientRect();
    const len = path.getTotalLength();
    const ctm = path.getScreenCTM();
    if (!ctm || len <= 0) return { found: false, reason: 'empty', len };
    const uiBlock = '#gh-route-bar,#gh-route-drawer,#gh-route-reset-menu,.filter-panel,.mhy-map__control,.leaflet-popup,.gt-popup-root,#gh-manual-loc-dock,#gh-manual-loc-banner';
    const fracs = [0.9, 0.85, 0.95, 0.8, 0.75, 0.7, 0.65, 0.6, 0.55, 0.5, 0.45, 0.4, 0.35, 0.3, 0.25, 0.2, 0.15, 0.1, 0.97];
    const blockers = [];
    for (const frac of fracs) {
      const p = path.getPointAtLength(len * frac);
      const sx = ctm.a * p.x + ctm.c * p.y + ctm.e;
      const sy = ctm.b * p.x + ctm.d * p.y + ctm.f;
      if (sx < 10 || sy < 10 || sx > innerWidth - 10 || sy > innerHeight - 10) continue;
      const top = document.elementFromPoint(sx, sy);
      const blockedByUi = !top || Boolean(top.closest(uiBlock)) || !(mapEl.contains(top) || top === mapEl);
      const cx = sx - cr.left;
      const cy = sy - cr.top;
      const hasPin = Boolean(ci && ci._markers && typeof ci._markers.search === 'function'
        && ci._markers.search({ minX: cx, minY: cy + 12, maxX: cx, maxY: cy + 22 })
          .some((item) => item && item.data && (!item.data.options || item.data.options.opacity !== 0)));
      if (!blockedByUi && !hasPin) return { found: true, x: sx, y: sy, frac };
      if (blockers.length < 4) {
        blockers.push({ frac, x: Math.round(sx), y: Math.round(sy), hasPin, top: top && (top.tagName + (top.id ? '#' + top.id : '') + '.' + String(top.className && top.className.baseVal !== undefined ? top.className.baseVal : top.className || '').slice(0, 40)) });
      }
    }
    return { found: false, reason: 'covered', len: Math.round(len), blockers };
  })()`);
  const findBadgePt = (secIdx) => w.page.eval(`(() => {
    const ctx = window.__GH_BRIDGE__ && window.__GH_BRIDGE__.getContext && window.__GH_BRIDGE__.getContext();
    const map = ctx && ctx.map;
    const badge = document.querySelector('#gh-tsp-route-svg .gh-route-sec-badge[data-sec-idx="${secIdx}"]');
    if (!map || !badge) return null;
    const ci = ctx.ciLayer;
    const mapEl = map.getContainer();
    const cr = mapEl.getBoundingClientRect();
    const r = badge.getBoundingClientRect();
    const x = r.x + r.width / 2;
    const y = r.y + r.height / 2;
    const top = document.elementFromPoint(x, y);
    const uiBlock = '#gh-route-bar,#gh-route-drawer,#gh-route-reset-menu,.filter-panel,.mhy-map__control,.leaflet-popup,.gt-popup-root,#gh-manual-loc-dock,#gh-manual-loc-banner';
    if (!top || top.closest(uiBlock) || !(mapEl.contains(top) || top === mapEl)) return null;
    const cx = x - cr.left;
    const cy = y - cr.top;
    const hasPin = Boolean(ci && ci._markers && typeof ci._markers.search === 'function'
      && ci._markers.search({ minX: cx, minY: cy + 12, maxX: cx, maxY: cy + 22 })
        .some((item) => item && item.data && (!item.data.options || item.data.options.opacity !== 0)));
    return hasPin ? null : { x, y };
  })()`);
  let closedDrawerForOverview = false;
  let hitRes = await findOverviewHit(1);
  if (!hitRes || !hitRes.found) {
    await click(w.page, '#gh-route-drawer .gh-drawer-close');
    await untilPage(w.page, `!document.querySelector('#gh-route-drawer')`, 3000, 'drawer closed for overview click');
    closedDrawerForOverview = true;
    hitRes = await waitUntil(async () => {
      const r = await findOverviewHit(1);
      return r && r.found ? r : null;
    }, 3000, 60) || await findOverviewHit(1);
  }
  if (!hitRes || !hitRes.found) throw new Error('no uncovered point found on .gh-route-overview-hit[data-sec-idx="1"]: ' + JSON.stringify(hitRes));
  const hitPt = { x: hitRes.x, y: hitRes.y };
  await clickAt(w.page, hitPt.x, hitPt.y);
  await untilBar(w, 'S2/2 0/2');
  t.check('clicking a route overview leg (.gh-route-overview-hit) switches to that section',
    (await getRouteState(app)).active_section === 1, { hitPt, active: (await getRouteState(app)).active_section });
  // Clicking the overview leg starts an animated fitBounds that redraws #gh-tsp-route-svg every
  // frame; wait until the map stops moving and the badge stays still before clicking it.
  let prevBadge = null;
  const badgePt = await waitUntil(async () => {
    const cur = await findBadgePt(0);
    const settled = await w.page.eval(`(() => {
      const m = window.__GH_BRIDGE__ && window.__GH_BRIDGE__.getContext && window.__GH_BRIDGE__.getContext().map;
      if (!m || (m._panAnim && m._panAnim._inProgress) || m._animatingZoom) return null;
      const c = m.getCenter();
      return { lat: c.lat, lng: c.lng, z: m.getZoom() };
    })()`);
    if (!cur || !settled) { prevBadge = null; return null; }
    const still = prevBadge
      && Math.hypot(cur.x - prevBadge.x, cur.y - prevBadge.y) < 1
      && Math.abs(settled.lat - prevBadge.lat) < 0.05
      && Math.abs(settled.lng - prevBadge.lng) < 0.05
      && settled.z === prevBadge.z;
    prevBadge = { ...cur, ...settled };
    return still ? cur : null;
  }, 4000, 80);
  if (!badgePt) throw new Error('no uncovered point found on .gh-route-sec-badge[data-sec-idx="0"]');
  await clickAt(w.page, badgePt.x, badgePt.y);
  await untilBar(w, 'S1/2 2/3');
  t.check('clicking a section overview badge (.gh-route-sec-badge) switches back to S1',
    (await getRouteState(app)).active_section === 0, { badgePt, active: (await getRouteState(app)).active_section });
  if (closedDrawerForOverview) {
    await click(w.page, '#gh-route-bar .gh-route-sec-btn');
    await untilPage(w.page, `document.querySelectorAll('#gh-route-drawer .gh-drawer-row').length === 2`, 4000, 'route drawer reopened');
  }
  await click(w.page, '#gh-route-drawer .gh-drawer-chip:nth-child(4)'); // Hide done toggle on
  await untilPage(w.page, "document.querySelector('.gh-drawer-chip:nth-child(4).is-on')", 2000, 'Hide done active');
  await click(w.page, '#gh-route-drawer .gh-drawer-chip:nth-child(4)'); // Hide done toggle off
  t.check('drawer chips (Fit all, All, Active only, Hide done) update app and UI',
    isSecEnabled(await getRouteState(app), 1) && await w.page.eval("!document.querySelector('.gh-drawer-chip:nth-child(4).is-on')"));

  // Clicking a section row switches to S2, then back to S1.
  await click(w.page, '#gh-route-drawer .gh-drawer-row[data-sec-idx="1"] .gh-drawer-name');
  await untilBar(w, 'S2/2 0/2');
  await click(w.page, '#gh-route-drawer .gh-drawer-row[data-sec-idx="0"] .gh-drawer-name');
  await untilBar(w, 'S1/2 2/3');
  t.check('clicking a row in the drawer switches the active section', (await getRouteState(app)).active_section === 0);

  // Per-section reset button (.gh-drawer-reset) inside S1 resets S1 from 2/3 back to 0/3.
  // Stop between pickups. At frame 214 auto-pass can collect Spot Two immediately after reset.
  await click(w.page, '#gh-route-drawer .gh-drawer-row[data-sec-idx="0"] .gh-drawer-reset');
  await untilBar(w, 'S1/2 0/3');
  await untilRead(app, 'nav_hud', /S[1l]\b.*#?[1l]\/?3|Spot One/i, 4000, 'HUD back on S1 stop 1 after drawer reset');
  await untilLeadsTo(app, '', 4000);
  st = await getRouteState(app);
  t.check('drawer section reset resets S1 progress in app, HUD and map', st.section_done === 0 && st.active_section === 0, st);

  // Drawer export button posts POST /route { action: 'export', only_enabled: true } and triggers download.
  const dlBefore1 = downloads.count();
  const hjBefore1 = hijacks.length;
  const expReq1 = w.link.log.length;
  await click(w.page, '#gh-route-drawer .gh-drawer-export');
  const expRes1 = await waitUntil(
    () => w.link.requests('/route', expReq1).find((r) => r.status === 200 && r.body && r.body.action === 'export' && r.body.only_enabled === true),
    6000,
    50,
  );
  t.check('drawer export requests enabled-sections export from desktop app', Boolean(expRes1), expRes1);
  const started1 = await waitUntil(() => downloads.count() > dlBefore1 || hijacks.length > hjBefore1, 3000, 50);
  const drawerDl = downloads.count() > dlBefore1 ? await downloads.next(5000) : null;
  t.check('drawer export downloads .ghroute.json without HoYoLAB hijacking <a download> into window.open',
    Boolean(drawerDl && /\.json$/i.test(drawerDl.name) && drawerDl.json && drawerDl.json.sections && drawerDl.json.sections.length === 2),
    { started1, dl: drawerDl && drawerDl.name, hijacked: hijacks.slice(hjBefore1) });

  // Close drawer button (.gh-drawer-close).
  await click(w.page, '#gh-route-drawer .gh-drawer-close');
  const closed = await untilPage(w.page, `!document.querySelector('#gh-route-drawer')`, 3000, 'drawer closed');
  t.check('drawer close button closes #gh-route-drawer', closed);

  // 5. Route bar Export button posts POST /route { action: 'export' } and triggers download.
  const dlBefore2 = downloads.count();
  const hjBefore2 = hijacks.length;
  const expReq2 = w.link.log.length;
  await click(w.page, '#gh-route-bar .gh-route-group:last-of-type > .gh-route-btn:nth-child(3)');
  const expRes2 = await waitUntil(
    () => w.link.requests('/route', expReq2).find((r) => r.status === 200 && r.body && r.body.action === 'export'),
    6000,
    50,
  );
  t.check('route bar Export button requests route export from desktop app', Boolean(expRes2), expRes2);
  await waitUntil(() => downloads.count() > dlBefore2 || hijacks.length > hjBefore2, 3000, 50);
  const barDl = downloads.count() > dlBefore2 ? await downloads.next(5000) : null;
  t.check('route bar Export downloads .ghroute.json without HoYoLAB hijacking <a download> into window.open',
    Boolean(barDl && /\.json$/i.test(barDl.name) && barDl.json && barDl.json.title === 'Mora Line'),
    { dl: barDl && barDl.name, hijacked: hijacks.slice(hjBefore2) });

  // 6. Walk again so S1 has progress, switch to S2, then test Reset menu (section reset + reset all).
  await app.desktop({ focus: 'game' });
  await walk(app, 149, 235, 1.5);
  await untilBar(w, 'S1/2 2/3');

  // Reset this section via bar dropdown menu.
  await click(w.page, '#gh-route-bar .gh-route-reset-wrap > .gh-route-btn');
  await untilPage(w.page, `document.querySelectorAll('#gh-route-reset-menu .gh-reset-opt').length === 2`, 3000, 'reset dropdown menu');
  await click(w.page, '#gh-route-reset-menu .gh-reset-opt:not(.is-danger)');
  await untilBar(w, 'S1/2 0/3');
  t.check('route bar Reset -> this section resets S1 to 0/3', (await getRouteState(app)).section_done === 0);

  // Advance to S2 then Reset all -> returns to S1 0/3.
  await click(w.page, '#gh-route-bar .gh-route-btn.is-icon:last-of-type');
  await untilBar(w, 'S2/2 0/2');
  await click(w.page, '#gh-route-bar .gh-route-reset-wrap > .gh-route-btn');
  await untilPage(w.page, `Boolean(document.querySelector('#gh-route-reset-menu .gh-reset-opt.is-danger'))`, 3000, 'reset all option');
  await click(w.page, '#gh-route-reset-menu .gh-reset-opt.is-danger');
  await untilBar(w, 'S1/2 0/3');
  await untilRead(app, 'nav_hud', /S[1l]\b.*#?[1l]\/?3|Spot One/i, 4000, 'HUD back on S1 stop 1 after reset all');
  await untilLeadsTo(app, '', 4000);
  st = await getRouteState(app);
  t.check('route bar Reset -> entire route returns app, HUD and bar to S1/2 0/3', st.active_section === 0 && st.section_done === 0, st);

  // 7. Stop button clears route in app, HUD and map.
  await click(w.page, '#gh-route-bar .gh-route-btn.is-stop');
  await untilNoRoute(w);
  st = await getRouteState(app);
  const navAfterStop = (await app.state()).nav;
  t.check('Stop button clears route in app, HUD and web map',
    !st.active && (!navAfterStop.target_id || !String(navAfterStop.target_id).startsWith('bgi:')),
    { active: st.active, target: navAfterStop.target_id });
}
