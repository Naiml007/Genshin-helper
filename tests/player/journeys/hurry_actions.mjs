import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { waitUntil } from '../lib/cdp.mjs';
import { catchDownloads, click, clickAt, pickFiles, untilPage } from '../lib/pages.mjs';
import { CHESTS, overlay, startAtChests, untilTargeted } from '../lib/pins.mjs';
import { closePopup, openConnected, untilSurface } from '../lib/popup.mjs';
import { backToGame, fixture, openRoutePage, untilBar, untilLeadsTo, untilNoRoute, walk } from '../lib/routes.mjs';

export const id = 'hurry-actions';
export const title = 'M mở tắt nhanh, bấm 3 lần mọi phím tắt, nháy đúp thanh tuyến/ngăn/popup/importer và đổi hoặc dừng khi đang chờ';
export const covers = [
  'hotkey:nav_mark',
  'hotkey:nav_undo',
  'hotkey:route_prev',
  'hotkey:route_next',
  'hotkey:route_stop',
  'web:gh-route-btn',
  'web:gh-drawer-chip',
  'popup:toggle-radar-enabled',
  'importer:btn-start-sync',
];
export const world = { session: 'sess_20261127_011306', account: {}, frames: 'full' };

const { shipment } = CHESTS;

// 3-section Map 2 route placed near Snezhnaya frame 110 without colliding with exact chest pins.
const QUICK_ROUTE = {
  format: 'genshin-helper-route',
  version: 1,
  title: 'Hurry Loop',
  description: '',
  map_id: 2,
  source: { provider: 'manual' },
  sections: [
    { name: 'Sec One', stops: [{ id: 'h1', kind: 'collectible', name: 'Stop A1', map_id: 2, lat: -7190, lng: -5112 }, { id: 'h2', kind: 'collectible', name: 'Stop A2', map_id: 2, lat: -7205, lng: -5100 }] },
    { name: 'Sec Two', stops: [{ id: 'h3', kind: 'collectible', name: 'Stop B1', map_id: 2, lat: -7225, lng: -5105 }] },
    { name: 'Sec Three', stops: [{ id: 'h4', kind: 'collectible', name: 'Stop C1', map_id: 2, lat: -7255, lng: -5118 }] },
  ],
};

async function getRoute(app) {
  return (await app.http('GET', '/route')).body;
}

async function triplePress(app, keys) {
  await Promise.all([app.press(keys, 25), app.press(keys, 25), app.press(keys, 25)]);
}

// Clicks the live element's center `times` times without waiting for re-enable if click 1 disables it.
async function multiClick(tab, sel, times = 2) {
  const at = await tab.eval(`(() => {
    const e = document.querySelector(${JSON.stringify(sel)});
    if (!e || e.disabled) return null;
    e.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
    const r = e.getBoundingClientRect();
    return r.width && r.height ? { x: r.x + r.width / 2, y: r.y + r.height / 2 } : null;
  })()`);
  if (!at) throw new Error(`cannot multi-click ${sel}: not visible or disabled`);
  for (let i = 0; i < times; i++) await clickAt(tab, at.x, at.y, { count: i + 1 });
}

export async function run(w, t) {
  const { app } = w;
  const downloads = await catchDownloads(w);
  const routeFile = join(app.home, 'hurry_loop.ghroute.json');
  writeFileSync(routeFile, JSON.stringify(QUICK_ROUTE));

  // 1. M opened and closed quickly (short M-map spans at 2x speed), then walk back.
  await walk(app, 520, 565, 2.0);
  await walk(app, 790, 830, 2.0);
  await walk(app, 97, 110, 2.0);
  const hudAfterM = await untilSurface(app, 'nav_hud', (s) => Boolean(s), 4000, 'Mini-HUD returning after quick M open/close');
  const guideStuck = await overlay(app, 'mmap_guide');
  const posAfterM = (await app.state()).last_pos;
  t.check('quick M open/close restores Mini-HUD without leaving M-map guide stuck',
    Boolean(hudAfterM && !guideStuck && posAfterM && posAfterM.map_id === 2),
    { hudAfterM: Boolean(hudAfterM), guideStuck: Boolean(guideStuck), posAfterM });

  // 2. Every hotkey pressed 3x quickly.
  await startAtChests(w);
  const routePage = await openRoutePage(w, 'import');
  await pickFiles(routePage, '#import-files', [routeFile]);
  await untilPage(routePage, `!document.querySelector('#btn-import-merge').disabled`, 3000, 'route file picked');
  await click(routePage, '#btn-import-merge');
  await untilPage(routePage, `!document.querySelector('#global-banner').hidden`, 5000, 'route imported');
  await backToGame(w, routePage);
  await untilBar(w, 'Hurry Loop S1/3');

  // Route step/stop + nav hotkeys pressed 3x rapidly.
  await triplePress(app, 'alt+f6');
  await triplePress(app, 'alt+f5');
  await triplePress(app, 'alt+e');
  await triplePress(app, 'alt+f2');
  await triplePress(app, 'alt+v');
  await triplePress(app, 'alt+b');
  await triplePress(app, 'alt+h');
  await triplePress(app, 'alt+n');
  await triplePress(app, 'alt+x');
  await triplePress(app, 'alt+`');
  await triplePress(app, 'alt+f3');
  await triplePress(app, 'alt+q');
  await app.desktop({ focus: 'game', browser_open: true });
  await triplePress(app, 'alt+f12');
  await triplePress(app, 'alt+f7');

  // Close any note modal(s) that alt+f12 opened asynchronously (it may save multiple bundles),
  // turn edit mode off, unlock floor, turn radar off, ensure HUD on.
  const dismissDiagModal = () => w.page.eval(`document.querySelector('#gh-diag-note-modal')?.remove()`);
  await untilPage(w.page, `Boolean(document.querySelector('#gh-diag-note-modal'))`, 3000, 'diag modal after alt+f12').catch((err) => { void err; });
  await dismissDiagModal();
  const stAfterAll = await app.state();
  if (stAfterAll.ui && stAfterAll.ui.nav_edit_mode) await app.press('alt+f3');
  if ((await app.config()).radar_enabled) await app.press('alt+`');
  if (!(await app.config()).nav_hud_enabled) await app.press('alt+x');
  if (await w.page.eval(`Boolean(document.querySelector('#gh-manual-lock-badge')?.checkVisibility())`)) {
    await click(w.page, '#gh-manual-lock-badge').catch((err) => { void err; });
  }
  await untilNoRoute(w, 6000);
  await dismissDiagModal();
  const routeStopped = await getRoute(app);
  t.check('pressing all 16 hotkeys 3x rapidly keeps the app alive and stops the route cleanly',
    app.exitCode === undefined && !routeStopped.active,
    { exitCode: app.exitCode, routeActive: routeStopped.active });

  // Rapid 3x Alt+F and 3x Alt+T on the near shipment chest: must NEVER mark twice or confirm a far chest.
  await app.desktop({ focus: 'game', browser_open: true });
  await walk(app, 97, 110, 2);
  await untilLeadsTo(app, '', 4000);
  const callsBeforeMark = w.account.calls.length;
  await triplePress(app, 'alt+f');
  await waitUntil(() => w.account.markedIds(2).includes(Number(shipment.id)), 6000, 60);
  const dupMark = await waitUntil(
    () => (w.account.calls.slice(callsBeforeMark).filter((c) => !c.is_delete && c.ids.includes(Number(shipment.id))).length > 1 ? true : null),
    600,
    50,
  );
  const addCalls = w.account.calls.slice(callsBeforeMark).filter((c) => !c.is_delete && c.ids.includes(Number(shipment.id)));
  const otherAdds = w.account.calls.slice(callsBeforeMark).filter((c) => !c.is_delete && !c.ids.includes(Number(shipment.id)));
  t.check('pressing Alt+F 3x rapidly never marks the same chest twice',
    !dupMark && addCalls.length === 1,
    { addCalls, marked: w.account.markedIds(2) });
  // Known fault: state.rs handle_nav_mark_hotkey sets nav_mark_confirm with no arming delay, so press 2 arms and press 3 immediately confirms a far (44 m) chest.
  t.known('pressing Alt+F 3x rapidly does not accidentally confirm a second far chest',
    otherAdds.length === 0,
    { otherAdds, marked: w.account.markedIds(2) });
  await triplePress(app, 'alt+t');
  await waitUntil(() => w.account.markedIds(2).length === 0, 6000, 60);
  t.check('pressing Alt+T 3x rapidly returns cleanly to zero marks',
    w.account.markedIds(2).length === 0,
    { marked: w.account.markedIds(2) });

  // 3. Double clicks on Route Bar & Drawer + stopping while section change is in flight.
  const loadRoute = async () => {
    const p = await openConnected(w);
    await click(p, '#tab-btn-tools');
    await click(p, '#btn-route-import');
    await pickFiles(p, '#input-route-file', [routeFile]);
    await untilPage(p, `/Hurry Loop/.test(document.querySelector('#route-status-text').textContent)`, 5000, 'Hurry Loop loaded in popup');
    await closePopup(w);
    await untilBar(w, 'Hurry Loop S1/3', 6000);
  };
  await loadRoute();

  // Delay the section response by 600 ms so the server processes section change, Stop clears it,
  // and then the stale section reply arrives: route must NOT resurrect!
  await dismissDiagModal();
  const secReqBefore = w.link.log.length;
  w.link.delay('/route', 600, { count: 1, match: (b) => b && b.action === 'section', phase: 'response' });
  await click(w.page, '#gh-route-bar .gh-route-btn.is-icon:last-of-type');
  await waitUntil(() => w.link.requests('/route', secReqBefore).some((r) => r.body && r.body.action === 'section'), 3000, 30);
  await click(w.page, '#gh-route-bar .gh-route-btn.is-stop');
  await untilNoRoute(w, 4000);
  const resDone = await waitUntil(async () => {
    return (await getRoute(app)).active || await w.page.eval(`Boolean(document.querySelector('#gh-route-bar'))`);
  }, 1100, 40);
  t.check('stopping route while a section switch is in flight never resurrects the route',
    !resDone && !(await getRoute(app)).active,
    { resurrected: resDone, route: await getRoute(app) });

  // Re-load route for route-bar & drawer double clicks.
  await loadRoute();
  const dlBeforeBar = downloads.count();
  w.link.delay('/route', 300, { count: 1, match: (b) => b && b.action === 'export' });
  await click(w.page, '#gh-route-bar .gh-route-group:last-of-type > .gh-route-btn:nth-child(3)');
  await click(w.page, '#gh-route-bar .gh-route-group:last-of-type > .gh-route-btn:nth-child(3)');
  await downloads.next(6000);
  const barDupDl = await waitUntil(() => downloads.count() > dlBeforeBar + 1, 600, 50);
  t.check('double-clicking route bar Export downloads only once',
    !barDupDl && downloads.count() === dlBeforeBar + 1,
    { count: downloads.count() - dlBeforeBar });

  // Open drawer: double-click Export, rapid chips (Active only -> All with first delayed).
  await click(w.page, '#gh-route-bar .gh-route-sec-btn');
  await untilPage(w.page, `document.querySelectorAll('#gh-route-drawer .gh-drawer-row').length === 3`, 4000, 'drawer open');
  const dlBeforeDrawer = downloads.count();
  w.link.delay('/route', 300, { count: 1, match: (b) => b && b.action === 'export' });
  await click(w.page, '#gh-route-drawer .gh-drawer-export');
  await click(w.page, '#gh-route-drawer .gh-drawer-export');
  await downloads.next(6000);
  const drawerDupDl = await waitUntil(() => downloads.count() > dlBeforeDrawer + 1, 600, 50);
  t.check('double-clicking drawer Export downloads only once',
    !drawerDupDl && downloads.count() === dlBeforeDrawer + 1,
    { count: downloads.count() - dlBeforeDrawer });

  const toggleSince = w.link.log.length;
  w.link.delay('/route', 350, { count: 1, match: (b) => b && b.action === 'set_sections_enabled' });
  await click(w.page, '#gh-route-drawer .gh-drawer-chip:nth-child(3)'); // Active only
  await click(w.page, '#gh-route-drawer .gh-drawer-chip:nth-child(2)'); // All immediately
  await waitUntil(() => w.link.requests('/route', toggleSince).filter((r) => r.body && r.body.action === 'set_sections_enabled' && r.status > 0).length >= 2, 4000, 50);
  const allEnabled = await waitUntil(async () => {
    const rt = await getRoute(app);
    return rt.enabled_section_count === 3 && await w.page.eval(`[...document.querySelectorAll('#gh-route-drawer .gh-drawer-chk')].every((c) => c.checked)`);
  }, 4000, 60);
  t.check('rapid drawer chips Active only -> All leaves all 3 sections enabled (last choice wins)',
    Boolean(allEnabled), { route: await getRoute(app) });

  await click(w.page, '#gh-route-bar .gh-route-btn.is-stop');
  await untilNoRoute(w, 6000);

  // 4. Double clicks on Popup toggles with slow first response (last choice must win).
  const popup = await openConnected(w);
  const radarSince = w.link.log.length;
  w.link.delay('/set_radar', 450, { count: 1 });
  await click(popup, 'label[for=toggle-radar-enabled]'); // ON (delayed)
  await click(popup, 'label[for=toggle-radar-enabled]'); // OFF (fast)
  await waitUntil(() => w.link.requests('/set_radar', radarSince).filter((r) => r.status > 0).length >= 2, 5000, 50);
  const radarFinal = await waitUntil(async () => {
    const uiOff = await popup.eval(`!document.querySelector('#toggle-radar-enabled').checked`);
    return uiOff && app.config().radar_enabled === false;
  }, 2000, 50);
  t.check('rapid Radar toggle ON -> OFF with slow first reply ends OFF (last choice wins)',
    Boolean(radarFinal), { ui: await popup.eval(`document.querySelector('#toggle-radar-enabled').checked`), cfg: app.config().radar_enabled });

  // Double click HUD edit button with slow first reply: must toggle ONCE (not double-toggle).
  const hudEditSince = w.link.log.length;
  w.link.delay('/set_nav_hud', 350, { count: 1 });
  await multiClick(popup, '#btn-hud-edit', 2);
  await waitUntil(() => w.link.requests('/set_nav_hud', hudEditSince).some((r) => r.status > 0), 4000, 50);
  const editCalls = w.link.requests('/set_nav_hud', hudEditSince).length;
  const editOn = (await app.state()).ui.nav_edit_mode;
  t.check('double-clicking HUD edit button sends one toggle while in flight',
    editCalls === 1 && editOn === true, { editCalls, editOn });
  if (editOn) {
    await click(popup, '#btn-hud-edit');
    await app.until((s) => !s.ui.nav_edit_mode, 3000, 'HUD edit mode exited');
  }
  t.check('no script error in popup', popup.errors.length === 0, popup.errors);
  await closePopup(w);

  // 5. Importer: switch source tab while preview is in flight + triple-click Start & Undo.
  const impTab = await w.openExtensionPage('importer.html');
  try {
    await impTab.send('Page.enable');
    await impTab.send('Runtime.enable');
    await impTab.send('Page.bringToFront');
    await untilPage(impTab, `document.querySelector('#dot-engine.is-ok') && document.querySelector('#dot-hoyolab.is-ok')`, 15000, 'Importer ready');
    await click(impTab, '#src-tab-appsample');
    const prevSince = w.link.log.length;
    w.link.delay('/cross_map_import_preview', 700, { count: 1 });
    await pickFiles(impTab, '#input-appsample-file', [fixture('appsample_sample.json')]);
    await untilPage(impTab, `!document.querySelector('#preview-loading').hidden`, 4000, 'preview loading');
    await click(impTab, '#src-tab-kongying');
    await waitUntil(() => w.link.requests('/cross_map_import_preview', prevSince).some((r) => r.status > 0), 15000, 60);
    const previewLeaked = await waitUntil(
      () => impTab.eval(`!document.querySelector('#preview-body').hidden`),
      400,
      50,
    );
    t.check('switching Importer tab while preview is in flight discards the stale preview',
      !previewLeaked, { previewLeaked });

    // Switch back to AppSample, triple-click Start Sync, then triple-click Undo while list fetch is slow.
    await click(impTab, '#src-tab-appsample');
    await pickFiles(impTab, '#input-appsample-file', [fixture('appsample_sample.json')]);
    await untilPage(impTab, `!document.querySelector('#preview-body').hidden && document.querySelector('#kpi-selected').textContent.trim() === '105'`, 20000, 'AppSample preview ready');
    const syncCallsBefore = w.account.calls.length;
    await multiClick(impTab, '#btn-start-sync', 3);
    await untilPage(impTab, `!document.querySelector('#sync-banner').hidden && document.querySelector('#sync-banner').classList.contains('is-success')`, 15000, 'sync done');
    const syncBatches = w.account.calls.slice(syncCallsBefore).filter((c) => c.endpoint === 'batch_mark_map_point' && !c.is_delete);
    t.check('triple-clicking Start Sync writes exactly 2 batches (80 + 25 = 105 pins)',
      syncBatches.length === 2 && w.account.markedIds(2).length === 105,
      { batches: syncBatches.map((b) => b.ids.length), marked: w.account.markedIds(2).length });

    await untilPage(impTab, `document.querySelectorAll('#history-list .history-row button').length >= 1`, 6000, 'undo button');
    w.account.failNext('mark_map_point_list', { delayMs: 500 });
    const undoCallsBefore = w.account.calls.length;
    await multiClick(impTab, '#history-list .history-row button', 3);
    await untilPage(impTab, `document.querySelectorAll('#history-list .badge-reverted').length >= 1 && !document.querySelector('#sync-banner').hidden`, 15000, 'undo done');
    const undoBatches = w.account.calls.slice(undoCallsBefore).filter((c) => c.endpoint === 'batch_mark_map_point' && c.is_delete);
    t.check('triple-clicking Undo during slow readiness check sends only 2 delete batches and clears all marks',
      undoBatches.length === 2 && w.account.markedIds(2).length === 0,
      { undoBatches: undoBatches.map((b) => b.ids.length), marked: w.account.markedIds(2).length });
  } finally {
    await impTab.send('Page.close').catch((err) => { void err; });
  }
}
