import { EXT_ID, waitUntil } from '../lib/cdp.mjs';
import { installFakeAccount } from '../lib/fake_hoyolab.mjs';
import { click, pickFiles, untilPage } from '../lib/pages.mjs';
import { CHESTS, overlay, showPins, startAtChests, untilReads, untilTargeted, zoomIn } from '../lib/pins.mjs';
import { fixture, untilLeadsTo, walk } from '../lib/routes.mjs';
import { MAP_URL } from '../lib/world.mjs';

export const id = 'bad-network-tabs';
export const title = 'Mất mạng rồi có lại, tải lại giữa lúc ghim chậm, hai tab bản đồ, đóng mở tab, đổi bản đồ khi đang chờ, sai tài khoản khi nhập';
export const covers = [
  'event:NAV_MARK_PIN',
  'hotkey:nav_mark',
  'hotkey:nav_undo',
  'route:POST /tab_visibility',
  'importer:btn-start-sync',
];
export const world = { session: 'sess_20261127_011306', account: {} };

const NO_REFLOW_SOURCE = `(() => {
  if (location.host !== 'act.hoyolab.com') return;
  const stop = () => {
    if (!document.head) return false;
    if (!document.getElementById('__gh_player_no_reflow')) {
      const s = document.createElement('style');
      s.id = '__gh_player_no_reflow';
      s.textContent = '.reflow-hacker{animation:none!important}';
      document.head.appendChild(s);
    }
    return true;
  };
  if (!stop()) {
    const mo = new MutationObserver(() => { if (stop()) mo.disconnect(); });
    mo.observe(document, { childList: true, subtree: true });
    document.addEventListener('DOMContentLoaded', () => { if (stop()) mo.disconnect(); }, { once: true });
  }
})();`;

const { shipment, containers } = CHESTS;

async function ensureFilterSelected(w, label) {
  let prev = '';
  const settled = await waitUntil(async () => {
    const state = await w.page.eval(`(() => {
      const mist = document.querySelector('.map-loading');
      if (mist && getComputedStyle(mist).display !== 'none') return null;
      const el = [...document.querySelectorAll('.filter-item')].find((e) => (e.textContent || '').includes(${JSON.stringify(label)}));
      if (!el) return null;
      const r = el.getBoundingClientRect();
      const sc = document.querySelector('.filter-panel__body-right');
      return [sc ? sc.scrollHeight : 0, Math.round(r.x), Math.round(r.y), el.classList.contains('filter-item--selected') ? 1 : 0].join(',');
    })()`);
    const ok = Boolean(state && state === prev);
    prev = state || '';
    return ok ? state : null;
  }, 15000, 100);
  if (!settled) throw new Error(`filter item ${label} did not settle within 15000 ms`);
  if (settled.endsWith(',1')) return;
  await showPins(w, label);
}

async function openMapTab(w, mapId = 2) {
  const tab = await w.chrome.newPage();
  await tab.send('Page.addScriptToEvaluateOnNewDocument', { source: NO_REFLOW_SOURCE });
  const acct = await installFakeAccount(tab, { shared: w.account.shared });
  await tab.send('Page.navigate', { url: MAP_URL(mapId, 'vi-vn') });
  const ok = await waitUntil(async () => {
    return tab.eval('!!(window.__GH_BRIDGE__ && window.__GH_BRIDGE__.getContext() && window.__GH_BRIDGE__.getContext().map)');
  }, 30000, 80);
  if (!ok) throw new Error(`extra map tab on map ${mapId} did not load within 30 s`);
  if (w.chrome.boostPriority) await w.chrome.boostPriority();
  return { tab, acct };
}

export async function run(w, t) {
  const { app } = w;
  const marked = () => w.account.markedIds(2).map(String).sort().join(',');
  const markCallsFor = (since, pinId, isDelete = false) =>
    w.account.calls.slice(since).filter((c) => c.ok && Boolean(c.is_delete) === isDelete && c.ids.includes(Number(pinId)));

  // 1. Internet outage and recovery while walking (HoYoLAB unreachable, local app alive).
  await startAtChests(w);
  await zoomIn(w);
  await untilTargeted(w, shipment, false);
  const startPos = (await w.web()).player;

  await w.account.setOffline(true);
  await walk(app, 111, 148, 2);
  const offlineAppPos = (await app.state()).last_pos;
  const offlineWeb = await w.untilWeb(
    (s) => s.player && Math.hypot(s.player.lat - startPos.lat, s.player.lng - startPos.lng) > 5,
    4000,
    'web map arrow moving while HoYoLAB is offline',
  ).catch(() => null);
  t.check('while HoYoLAB is offline, local app and web map keep following the player',
    Boolean(offlineWeb && offlineAppPos && await overlay(app, 'nav_hud')),
    { startPos, offlineAppPos, offlineWeb: offlineWeb && offlineWeb.player });

  // Try marking while offline: must warn and must not lose the chest or commit a mark.
  await walk(app, 97, 110, 2);
  await untilLeadsTo(app, '', 4000);
  const offlineCallsBefore = w.account.calls.length;
  const offlineSince = app.mark();
  await app.press('alt+f');
  const offlineWarn = await app.waitEvent((e) => e.ev === 'sound' && e.kind === 'warning', 8000, 'warning beep for offline mark', offlineSince).catch(() => null);
  t.check('marking while HoYoLAB is offline warns and records no mark',
    Boolean(offlineWarn) && w.account.calls.length === offlineCallsBefore && marked() === '',
    { offlineWarn, callsDelta: w.account.calls.length - offlineCallsBefore, marked: marked() });
  const hudAfterOfflineFail = await waitUntil(async () => {
    const d = await untilLeadsTo(app, '', 2000).catch(() => NaN);
    return Math.abs(d - 16) <= 2.5 ? d : null;
  }, 4000, 60);
  t.check('after offline mark failure, HUD still leads back to the unmarked chest',
    hudAfterOfflineFail !== null, { dist: hudAfterOfflineFail });

  // Restore internet: marking and undoing work again without restarting.
  await w.account.setOffline(false);
  await walk(app, 97, 110, 2);
  await untilLeadsTo(app, '', 4000);
  const onlineSince = w.account.calls.length;
  await app.press('alt+f');
  const onlineMarked = await waitUntil(() => marked() === shipment.id, 6000, 60);
  t.check('after internet returns, marking succeeds once without restart',
    Boolean(onlineMarked) && markCallsFor(onlineSince, shipment.id, false).length === 1,
    { marked: marked(), calls: w.account.calls.slice(onlineSince) });
  const undoFbSince = w.link.log.length;
  await app.press('alt+t');
  const undoOk = await waitUntil(() => marked() === '', 6000, 60);
  t.check('after internet returns, undo succeeds cleanly', undoOk, { marked: marked() });
  await waitUntil(() => w.link.requests('/action_feedback', undoFbSince).some((r) => r.body && r.body.action === 'unmark'), 4000, 50);
  await untilTargeted(w, shipment, false, 5000);

  // 2. Reload in the middle of marking a pin against a slow server.
  w.account.failNext('add_mark_map_point', { delayMs: 1200 });
  w.account.failNext('batch_mark_map_point', { delayMs: 1200 });
  const reloadCallsBefore = w.account.calls.length;
  const reqWait = w.account.waitNextRequest(['add_mark_map_point', 'batch_mark_map_point'], 8000);
  await app.press('alt+f');
  await reqWait;
  await w.page.send('Page.reload');
  await w.mapReady(25000);
  await waitUntil(() => markCallsFor(reloadCallsBefore, shipment.id, false).length >= 1, 5000, 60);
  await walk(app, 97, 110, 2);
  const webAfterReload = await w.untilWeb((s) => Boolean(s.player), 6000, 'player arrow after mid-mark reload').catch(() => null);
  const addCallsReload = markCallsFor(reloadCallsBefore, shipment.id, false);
  let lastDistAfterReload = NaN;
  const distAfterReloadOk = await waitUntil(async () => {
    const d = await untilLeadsTo(app, '', 2000).catch(() => NaN);
    if (Number.isFinite(d)) lastDistAfterReload = d;
    return Number.isFinite(d) && d > 30 ? d : null;
  }, 6000, 80);
  t.check('reloading mid-mark commits the mark exactly once and resumes following',
    addCallsReload.length === 1 && marked() === shipment.id && Boolean(webAfterReload),
    { addCalls: addCallsReload, marked: marked(), webAfterReload: Boolean(webAfterReload) });
  t.check('after mid-mark reload, HUD does not lead back to the already-marked chest',
    Boolean(distAfterReloadOk),
    { distAfterReload: lastDistAfterReload, hud: await app.read('nav_hud').catch(() => '') });
  // Undo via Alt+T (first ensure chests filter is selected on the reloaded page so tab can find the pin cleanly).
  await ensureFilterSelected(w, 'Rương Thường');
  await untilTargeted(w, containers, false, 6000).catch(() => null);
  await app.press('alt+t');
  t.check('undo after reload clears the mark once',
    await waitUntil(() => marked() === '', 6000, 60), { marked: marked() });

  // 3. Two map tabs open simultaneously: mark must fire EXACTLY ONCE (not doubled).
  const extra = await openMapTab(w, 2);
  const tab2 = extra.tab;
  await tab2.send('Page.bringToFront');
  await waitUntil(() => tab2.eval('!document.hidden'), 3000, 40);
  const savedPage = w.page;
  w.page = tab2;
  try {
    await ensureFilterSelected(w, 'Rương Thường');
  } finally {
    w.page = savedPage;
  }
  await walk(app, 97, 110, 2);
  await waitUntil(() => tab2.eval('Boolean(window.__GH_BRIDGE__ && window.__GH_BRIDGE__.getPlayerState())'), 5000, 60);
  const twoTabCallsBefore = w.account.calls.length;
  await app.press('alt+f');
  await waitUntil(() => marked() === shipment.id, 6000, 60);
  // Give a second idle tab a brief window to prove it does NOT emit a duplicate mark.
  const twoTabReqCount = await waitUntil(
    () => (markCallsFor(twoTabCallsBefore, shipment.id, false).length > 1 ? true : null),
    700,
    50,
  );
  const twoTabAdds = markCallsFor(twoTabCallsBefore, shipment.id, false);
  t.check('with two map tabs open, Alt+F marks the chest exactly once',
    !twoTabReqCount && twoTabAdds.length === 1 && marked() === shipment.id,
    { adds: twoTabAdds, marked: marked() });
  const twoTabUndoBefore = w.account.calls.length;
  await app.press('alt+t');
  await waitUntil(() => marked() === '', 6000, 60);
  const twoTabUndoDup = await waitUntil(
    () => (markCallsFor(twoTabUndoBefore, shipment.id, true).length > 1 ? true : null),
    600,
    50,
  );
  t.check('with two map tabs open, Alt+T undoes the chest exactly once',
    !twoTabUndoDup && markCallsFor(twoTabUndoBefore, shipment.id, true).length === 1,
    w.account.calls.slice(twoTabUndoBefore));

  // 4. Close BOTH map tabs while walking, then reopen a fresh tab without restarting the app.
  const visSinceClose = w.link.log.length;
  extra.acct.detach();
  w.account.detach();
  await tab2.send('Page.close');
  await savedPage.send('Page.close');
  await waitUntil(
    () => w.link.requests('/tab_visibility', visSinceClose).some((r) => r.body && r.body.closing === true),
    4000,
    40,
  );
  await walk(app, 111, 125, 2);
  t.check('app stays alive and Mini-HUD keeps running with zero map tabs open',
    app.exitCode === undefined && Boolean(await overlay(app, 'nav_hud')));

  const reopenStart = Date.now();
  const reopened = await openMapTab(w, 2);
  w.page = reopened.tab;
  w.account = reopened.acct;
  await w.mapReady(25000);
  await walk(app, 97, 110, 2);
  const backOnWeb = await w.untilWeb((s) => Boolean(s.player), 8000, 'player arrow on reopened map tab').catch(() => null);
  t.note('reopenTabFollowMs', `${Date.now() - reopenStart} ms`);
  t.check('reopening the map tab resumes live following without restarting the app',
    Boolean(backOnWeb && backOnWeb.mapId === 2),
    { backOnWeb: backOnWeb && backOnWeb.player });

  // 5. Rapid map switch while an answer is in flight: last map (2) must win.
  w.link.delay('/nearby_pins', 500, { count: 1 });
  await w.page.eval(`window.location.hash = '#/map/7'; window.dispatchEvent(new HashChangeEvent('hashchange'));`);
  await untilPage(w.page, `window.location.hash.includes('/map/7')`, 2000, 'hash changed to map 7');
  await w.page.eval(`window.location.hash = '#/map/2'; window.dispatchEvent(new HashChangeEvent('hashchange'));`);
  await w.mapReady(20000);
  await walk(app, 97, 110, 2);
  const finalMapWeb = await w.untilWeb(
    (s) => s.mapId === 2 && s.player && s.player.map_id === 2,
    8000,
    'last map choice (map 2) winning',
  ).catch(() => null);
  t.check('switching map 7 -> 2 quickly leaves the web map following on map 2',
    Boolean(finalMapWeb),
    { finalMapWeb });

  // 6. Wrong-account protection in Importer: refuse writing when cookie changes after preview.
  const impTab = await w.openExtensionPage('importer.html');
  try {
    await impTab.send('Page.enable');
    await impTab.send('Runtime.enable');
    await impTab.send('Page.bringToFront');
    await untilPage(impTab, `document.querySelector('#dot-engine.is-ok') && document.querySelector('#dot-hoyolab.is-ok')`, 15000, 'Importer ready');
    await click(impTab, '#src-tab-appsample');
    await pickFiles(impTab, '#input-appsample-file', [fixture('appsample_sample.json')]);
    await untilPage(impTab, `!document.querySelector('#preview-body').hidden`, 20000, 'Importer preview ready');
    await w.account.setAccountCookie('gh-wrong-account');
    const mismatchCallsBefore = w.account.calls.length;
    await click(impTab, '#btn-start-sync');
    await click(impTab, '#btn-start-sync');
    const mismatchBanner = await untilPage(
      impTab,
      `!document.querySelector('#sync-banner').hidden && /account_mismatch/i.test(document.querySelector('#sync-banner').textContent)`,
      12000,
      'account_mismatch banner in Importer',
    ).catch(() => null);
    t.check('Importer refuses to sync when HoYoLAB account changes after preview',
      Boolean(mismatchBanner) && w.account.calls.length === mismatchCallsBefore && marked() === '',
      { mismatchBanner, callsDelta: w.account.calls.length - mismatchCallsBefore });
    await w.account.setAccountCookie(w.account.uid);
  } finally {
    await impTab.send('Page.close').catch((err) => { void err; });
  }
}
