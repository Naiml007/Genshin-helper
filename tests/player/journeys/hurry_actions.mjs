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

async function doublePress(app, keys) {
  await Promise.all([app.press(keys, 25), app.press(keys, 25)]);
}

async function setControlValue(tab, sel, value) {
  await tab.eval(`(() => {
    const el = document.querySelector(${JSON.stringify(sel)});
    if (!el) throw new Error('missing ' + ${JSON.stringify(sel)});
    el.value = ${JSON.stringify(String(value))};
    el.dispatchEvent(new Event('change', { bubbles: true }));
  })()`);
}

async function clickRouteStepBtn(page, idx) {
  const at = await page.eval(`(() => {
    const grp = document.querySelectorAll('#gh-route-bar .gh-route-group')[1];
    const btns = grp ? grp.querySelectorAll('.gh-route-btn.is-icon') : [];
    const e = btns[${idx}];
    if (!e || e.disabled) return null;
    const r = e.getBoundingClientRect();
    return r.width && r.height ? { x: r.x + r.width / 2, y: r.y + r.height / 2 } : null;
  })()`);
  if (!at) throw new Error(`cannot click route step button [${idx}]`);
  await clickAt(page, at.x, at.y);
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
  // Alt+B pressed 3x leaves a floor locked by hand, and then the HUD shows no chest of the surface.
  const lockShown = `Boolean(document.querySelector('#gh-manual-lock-badge')?.checkVisibility())`;
  await untilPage(w.page, lockShown, 4000, 'the floor locked by Alt+B');
  await waitUntil(async () => {
    if (!await w.page.eval(lockShown)) return true;
    await click(w.page, '#gh-manual-lock-badge');
    return waitUntil(async () => !await w.page.eval(lockShown), 1500, 50);
  }, 6000, 50);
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
  // Far chest (44 m): pressing Alt+F 3x rapidly must arm on press 2 and ignore too-early press 3.
  t.check('pressing Alt+F 3x rapidly does not accidentally confirm a second far chest',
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

  // Re-load route for rapid section stepping + route-bar & drawer double clicks.
  await loadRoute();
  await dismissDiagModal();

  // Rapid route bar Next x2 (reply 1 delayed): player expects S1/3 -> S3/3 (two sections).
  const nextSince = w.link.log.length;
  w.link.delay('/route', 240, { count: 1, match: (b) => b && b.action === 'section', phase: 'response' });
  await clickRouteStepBtn(w.page, 1);
  await clickRouteStepBtn(w.page, 1);
  await waitUntil(() => w.link.requests('/route', nextSince).some((r) => r.body && r.body.action === 'section' && r.status > 0), 4000, 40);
  const afterNext2 = await waitUntil(async () => {
    const rt = await getRoute(app);
    return rt.active_section === 2 && await w.page.eval(`/S3\\/3/.test(document.querySelector('#gh-route-bar')?.textContent || '')`) ? rt : null;
  }, 2500, 50);
  t.check('clicking route bar Next twice quickly moves two sections (S1/3 -> S3/3)',
    Boolean(afterNext2), { route: await getRoute(app), bar: await w.page.eval(`document.querySelector('#gh-route-bar')?.textContent || ''`) });

  // Rapid route bar Prev x2 (reply 1 delayed): player expects S3/3 -> S1/3.
  const prevSince = w.link.log.length;
  w.link.delay('/route', 240, { count: 1, match: (b) => b && b.action === 'section', phase: 'response' });
  await clickRouteStepBtn(w.page, 0);
  await clickRouteStepBtn(w.page, 0);
  await waitUntil(() => w.link.requests('/route', prevSince).some((r) => r.body && r.body.action === 'section' && r.status > 0), 4000, 40);
  const afterPrev2 = await waitUntil(async () => {
    const rt = await getRoute(app);
    return rt.active_section === 0 && await w.page.eval(`/S1\\/3/.test(document.querySelector('#gh-route-bar')?.textContent || '')`) ? rt : null;
  }, 2500, 50);
  t.check('clicking route bar Prev twice quickly moves two sections (S3/3 -> S1/3)',
    Boolean(afterPrev2), { route: await getRoute(app), bar: await w.page.eval(`document.querySelector('#gh-route-bar')?.textContent || ''`) });

  // Rapid hotkeys Alt+F6 x2 and Alt+F5 x2: must also move two sections each.
  await doublePress(app, 'alt+f6');
  const hkNext2 = await waitUntil(async () => ((await getRoute(app)).active_section === 2 ? true : null), 2000, 40);
  t.check('pressing Alt+F6 twice quickly moves two sections (S1/3 -> S3/3)',
    Boolean(hkNext2), { route: await getRoute(app) });
  await doublePress(app, 'alt+f5');
  const hkPrev2 = await waitUntil(async () => ((await getRoute(app)).active_section === 0 ? true : null), 2000, 40);
  t.check('pressing Alt+F5 twice quickly moves two sections (S3/3 -> S1/3)',
    Boolean(hkPrev2), { route: await getRoute(app) });

  const dlBeforeBar = downloads.count();
  w.link.delay('/route', 220, { count: 1, match: (b) => b && b.action === 'export' });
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
  w.link.delay('/route', 220, { count: 1, match: (b) => b && b.action === 'export' });
  await click(w.page, '#gh-route-drawer .gh-drawer-export');
  await click(w.page, '#gh-route-drawer .gh-drawer-export');
  await downloads.next(6000);
  const drawerDupDl = await waitUntil(() => downloads.count() > dlBeforeDrawer + 1, 600, 50);
  t.check('double-clicking drawer Export downloads only once',
    !drawerDupDl && downloads.count() === dlBeforeDrawer + 1,
    { count: downloads.count() - dlBeforeDrawer });

  const toggleSince = w.link.log.length;
  w.link.delay('/route', 240, { count: 1, match: (b) => b && b.action === 'set_sections_enabled' });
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
  w.link.delay('/set_radar', 260, { count: 1 });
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
  w.link.delay('/set_nav_hud', 240, { count: 1 });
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

  // Rapid volume slider 80 -> 35 with slow first /set_audio: 35 wins.
  const volSince = w.link.log.length;
  w.link.delay('/set_audio', 240, { count: 1, match: (b) => b && typeof b.audio_volume === 'number' });
  await setControlValue(popup, '#range-audio-volume', 80);
  await setControlValue(popup, '#range-audio-volume', 35);
  await waitUntil(() => w.link.requests('/set_audio', volSince).filter((r) => r.status > 0).length >= 2, 5000, 50);
  const volFinal = await waitUntil(async () => {
    const uiVal = Number(await popup.eval(`document.querySelector('#range-audio-volume').value`));
    return uiVal === 35 && app.config().audio_volume === 35;
  }, 2000, 50);
  t.check('rapid volume slider 80 -> 35 with slow first reply ends at 35 (last choice wins)',
    Boolean(volFinal), { ui: await popup.eval(`document.querySelector('#range-audio-volume').value`), cfg: app.config().audio_volume });

  // Rapid update mode off -> notify with slow first /app_update: notify wins.
  await click(popup, '#version-badge');
  await untilPage(popup, `!document.querySelector('#update-drawer').hidden`, 2000, 'update drawer open');
  const updSince = w.link.log.length;
  w.link.delay('/app_update', 240, { count: 1, match: (b) => b && b.action === 'set_mode' });
  await setControlValue(popup, '#select-update-mode', 'off');
  await setControlValue(popup, '#select-update-mode', 'notify');
  await waitUntil(() => w.link.requests('/app_update', updSince).filter((r) => r.body && r.body.action === 'set_mode' && r.status > 0).length >= 2, 5000, 50);
  const updFinal = await waitUntil(async () => {
    const uiMode = await popup.eval(`document.querySelector('#select-update-mode').value`);
    return uiMode === 'notify' && app.config().app_update_mode === 'notify';
  }, 2000, 50);
  t.check('rapid update mode off -> notify with slow first reply ends at notify (last choice wins)',
    Boolean(updFinal), { ui: await popup.eval(`document.querySelector('#select-update-mode').value`), cfg: app.config().app_update_mode });
  await click(popup, '#btn-update-close');
  await untilPage(popup, `document.querySelector('#update-drawer').hidden`, 2000, 'update drawer closed');

  // Rapid controller safe-area ON -> OFF -> ON (POST 1 & 2 delayed; click 3 lands while POST 2 is in flight):
  // must save true, show true, and persist true when popup reopens.
  await click(popup, '#tab-btn-settings');
  await click(popup, '#hk-mode-gp');
  await untilPage(popup, `document.querySelector('#hk-gp-view').checkVisibility()`, 2000, 'controller view visible');
  const gpSafeSince = w.link.log.length;
  w.link.delay('/set_gamepad', 220, { count: 1, match: (b) => b && b.hud_safe_area === true });
  w.link.delay('/set_gamepad', 220, { count: 1, match: (b) => b && b.hud_safe_area === false });
  await click(popup, 'label[for=gp-safe-area-toggle]'); // ON (POST 1 delayed)
  await click(popup, 'label[for=gp-safe-area-toggle]'); // OFF (queued behind POST 1)
  await waitUntil(() => w.link.requests('/set_gamepad', gpSafeSince).some((r) => r.body && r.body.hud_safe_area === true && r.status > 0), 3000, 20);
  await click(popup, 'label[for=gp-safe-area-toggle]'); // ON while POST 2 (OFF) is in flight (last choice)
  await waitUntil(() => w.link.requests('/set_gamepad', gpSafeSince).filter((r) => r.body && typeof r.body.hud_safe_area === 'boolean' && r.status > 0).length >= 2, 5000, 40);
  const gpSafeOk = await waitUntil(async () => {
    const uiOn = await popup.eval(`document.querySelector('#gp-safe-area-toggle').checked`);
    return uiOn && app.config().gamepad.hud_safe_area === true;
  }, 2500, 50);
  t.check('rapid controller safe-area ON -> OFF -> ON with slow first reply ends ON (last choice wins)',
    Boolean(gpSafeOk), { ui: await popup.eval(`document.querySelector('#gp-safe-area-toggle').checked`), cfg: app.config().gamepad.hud_safe_area });

  // Rapid controller glyph playstation -> xbox with slow first /set_gamepad: xbox wins.
  const gpGlyphSince = w.link.log.length;
  w.link.delay('/set_gamepad', 240, { count: 1, match: (b) => b && typeof b.glyph_style === 'string' });
  await setControlValue(popup, '#gp-glyph-select', 'playstation');
  await setControlValue(popup, '#gp-glyph-select', 'xbox');
  await waitUntil(() => w.link.requests('/set_gamepad', gpGlyphSince).filter((r) => r.body && r.body.glyph_style && r.status > 0).length >= 2, 5000, 50);
  const gpGlyphOk = await waitUntil(async () => {
    const uiGlyph = await popup.eval(`document.querySelector('#gp-glyph-select').value`);
    return uiGlyph === 'xbox' && app.config().gamepad.glyph_style === 'xbox';
  }, 2000, 50);
  t.check('rapid controller glyph playstation -> xbox with slow first reply ends at xbox (last choice wins)',
    Boolean(gpGlyphOk), { ui: await popup.eval(`document.querySelector('#gp-glyph-select').value`), cfg: app.config().gamepad.glyph_style });

  t.check('no script error in popup', popup.errors.length === 0, popup.errors);
  await closePopup(w);

  // Reopen popup to verify controller safe-area & glyph persisted without stale background cache overwrite.
  const popupReopen = await openConnected(w);
  await click(popupReopen, '#tab-btn-settings');
  await click(popupReopen, '#hk-mode-gp');
  await untilPage(popupReopen, `document.querySelector('#hk-gp-view').checkVisibility()`, 2000, 'controller view reopened');
  const gpReopened = await popupReopen.eval(`({
    safeArea: document.querySelector('#gp-safe-area-toggle').checked,
    glyph: document.querySelector('#gp-glyph-select').value,
  })`);
  t.check('reopening popup shows controller safe-area ON and glyph xbox',
    gpReopened.safeArea === true && gpReopened.glyph === 'xbox', gpReopened);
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
