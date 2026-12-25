import { existsSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { waitUntil } from '../lib/cdp.mjs';
import { click, untilPage } from '../lib/pages.mjs';
import { CHESTS, overlay, startAtChests, untilReads, untilTargeted } from '../lib/pins.mjs';
import { closePopup, openConnected, photographPopup, untilSurface } from '../lib/popup.mjs';
import { backToGame, fixture, importRoute, openRoutePage, untilBar, untilNoRoute, untilRead, waitEventIn, walk } from '../lib/routes.mjs';

export const id = 'gamepad-play';
export const title = 'Chơi bằng tay cầm: bật tay cầm trong popup, ghi đủ 16 tổ hợp bằng tay cầm rồi dùng từng hành động trong game và kiểm tra HUD, radar, tuyến đường, bản đồ web';
export const covers = [
  'popup:gp-enabled-toggle',
  'popup:gp-box-nav_mark', 'popup:gp-box-nav_undo',
  'popup:gp-box-nav_next', 'popup:gp-box-nav_unlock',
  'popup:gp-box-nav_guide', 'popup:gp-box-nav_guide_next',
  'popup:gp-box-nav_detour', 'popup:gp-box-nav_floor',
  'popup:gp-box-nav_toggle', 'popup:gp-box-radar_toggle',
  'popup:gp-box-route_prev', 'popup:gp-box-route_next',
  'popup:gp-box-route_stop', 'popup:gp-box-nav_layout',
  'popup:gp-box-switch', 'popup:gp-box-debug',
  'route:POST /set_gamepad', 'route:POST /gamepad/record/start', 'route:GET /gamepad/record/status',
  'callback:on_set_gamepad', 'callback:on_gamepad_record',
  'event:GAMEPAD_UPDATED',
];
export const world = {
  session: 'sess_20261127_011306',
  account: {},
  frames: 'full',
  config: { gamepad: { enabled: false, user_configured: true } },
};

const BINDINGS = [
  { act: 'nav_mark', combo: 'r3+x', display: 'R3 + X' },
  { act: 'nav_undo', combo: 'r3+b', display: 'R3 + B' },
  { act: 'nav_next', combo: 'r3+rb', display: 'R3 + RB' },
  { act: 'nav_unlock', combo: 'r3+l3', display: 'R3 + L3' },
  { act: 'nav_guide', combo: 'r3+y', display: 'R3 + Y' },
  { act: 'nav_guide_next', combo: 'r3+a', display: 'R3 + A' },
  { act: 'nav_detour', combo: 'r3+dpad_up', display: 'R3 + D-Up' },
  { act: 'nav_floor', combo: 'r3+dpad_down', display: 'R3 + D-Down' },
  { act: 'nav_toggle', combo: 'l3+lb', display: 'L3 + LB' },
  { act: 'radar_toggle', combo: 'l3+rb', display: 'L3 + RB' },
  { act: 'route_prev', combo: 'r3+dpad_left', display: 'R3 + D-Left' },
  { act: 'route_next', combo: 'r3+dpad_right', display: 'R3 + D-Right' },
  { act: 'route_stop', combo: 'l3+b', display: 'L3 + B' },
  { act: 'nav_layout', combo: 'l3+y', display: 'L3 + Y' },
  { act: 'switch', combo: 'r3+view', display: 'R3 + View' },
  { act: 'debug', combo: 'lt+dpad_up', display: 'LT + D-Up' },
];

function diagFolders(app) {
  const dir = join(app.roaming, 'diagnostics');
  return existsSync(dir) ? readdirSync(dir).filter((f) => /^diag_/.test(f) && !f.endsWith('.zip')) : [];
}

export async function run(w, t) {
  const { app } = w;
  await startAtChests(w);

  await app.plugGamepad('xbox', 0);
  const plugged = await app.until(
    (s) => s.gamepad && s.gamepad.connected_controllers && s.gamepad.connected_controllers.length === 1 && s.gamepad,
    3000,
    'virtual Xbox controller connected',
  );
  t.check('virtual Xbox controller connects over XInput', plugged.connected_controllers[0].backend === 'xinput', plugged);

  // 1. Open popup -> Controller tab, enable support, record all 16 combos by pressing the virtual pad.
  const popup = await openConnected(w);
  await click(popup, '#tab-btn-settings');
  await click(popup, '#hk-mode-gp');
  await untilPage(popup, `document.querySelector('#hk-gp-view').checkVisibility()`, 3000, 'controller view visible');
  t.check('popup shows the connected controller badge',
    await untilPage(popup, `document.querySelector('#gp-conn-pill').classList.contains('is-connected')`, 3000, 'connected badge'));

  const enableLog = w.link.log.length;
  await click(popup, 'label[for=gp-enabled-toggle]');
  await waitUntil(() => w.link.requests('/set_gamepad', enableLog).some((r) => r.status === 200 && r.body && r.body.enabled === true), 4000, 40);
  await untilPage(popup, `document.querySelector('#gp-enabled-toggle').checked && !document.querySelector('#gp-rec-grid').classList.contains('is-paused')`, 2500, 'gamepad grid enabled');

  const pollStart = Date.now();
  for (const { act, combo, display } of BINDINGS) {
    const boxSel = `#gp-box-${act}`;
    await click(popup, boxSel);
    await untilPage(popup, `document.querySelector(${JSON.stringify(boxSel)}).classList.contains('is-recording')`, 2500, `recording ${act}`);
    await app.pressGamepad(combo);
    await untilPage(
      popup,
      `!document.querySelector(${JSON.stringify(boxSel)}).classList.contains('is-recording')
        && document.querySelector('#gp-display-${act}').textContent.trim() === ${JSON.stringify(display)}`,
      4000,
      `${act} recorded as ${display}`,
    );
  }

  const savedOk = await waitUntil(() => {
    const gp = app.config().gamepad;
    return gp && gp.enabled === true && BINDINGS.every(({ act, combo }) => gp.bindings[act] === combo);
  }, 4000, 50);
  const savedCfg = app.config().gamepad;
  t.check('all 16 controller combos recorded by button press save to config.json',
    Boolean(savedOk),
    BINDINGS.filter(({ act, combo }) => !savedCfg.bindings || savedCfg.bindings[act] !== combo).map(({ act }) => [act, savedCfg.bindings && savedCfg.bindings[act]]));

  const gotGpEvent = await waitUntil(
    () => w.link.log.some((e) => e.path.startsWith('/poll') && e.done && e.done >= pollStart && e.reply && e.reply.includes('GAMEPAD_UPDATED')),
    4000,
    40,
  );
  t.check('GAMEPAD_UPDATED reaches the browser over /poll', Boolean(gotGpEvent));
  await photographPopup(popup, t.dir, 'gp_all_bindings');
  await closePopup(w);

  await app.desktop({ focus: 'game', browser_open: true });
  await app.until((s) => s.gamepad && s.gamepad.foreground_active === true, 3000, 'gamepad active in game');

  const expectSound = async (act, combo, want) => {
    const since = app.mark();
    const t0 = Date.now();
    await app.pressGamepad(combo);
    if (want) await waitEventIn(app, (e) => e.ev === 'sound', 3000, `sound for ${act}`, since, t0);
  };

  // 2. nav_next (r3+rb) locks the nearest chest.
  await app.pressGamepad('r3+rb');
  await untilTargeted(w, CHESTS.shipment, true, 5000);
  const lockedNav = (await app.state()).nav;
  t.check('nav_next locks the shown chest on HUD and web',
    Boolean(lockedNav.locked_target_id || lockedNav.user_locked_id), lockedNav);

  // 3. nav_unlock (r3+l3) unlocks it.
  await expectSound('nav_unlock', 'r3+l3', true);
  await untilTargeted(w, CHESTS.shipment, false, 5000);
  const unlockedNav = (await app.state()).nav;
  t.check('nav_unlock unlocks the chest target',
    !unlockedNav.locked_target_id && !unlockedNav.user_locked_id, unlockedNav);

  // 4. nav_guide (r3+y) & 5. nav_guide_next (r3+a).
  await app.pressGamepad('r3+y');
  const guideOpened = await untilSurface(app, 'nav_hud', (s) => s && s.h > 300, 3000, 'guide card opened by controller');
  t.check('nav_guide opens the pin guide card', Boolean(guideOpened), guideOpened);

  await app.pressGamepad('r3+a');
  t.check('nav_guide_next announces or cycles guide suggestions',
    await untilReads(app, 'nav_hud', 'Ghim này không có gợi ý hướng dẫn khác', 3000), await app.read('nav_hud'));
  const zoomAt = Date.now();
  await app.pressGamepad('r3+y');
  await app.until((s) => s.ui && s.ui.guide_zoomed === true, 2500, 'guide card zoomed by controller');
  // Clear the 120 ms retrigger guard before sending the same chord a second time to close.
  await waitUntil(() => Date.now() - zoomAt >= 180, 400, 20);
  await app.pressGamepad('r3+y');
  await untilSurface(app, 'nav_hud', (s) => s && s.h < 250, 3000, 'guide card closed by controller');

  // 6. nav_mark (r3+x) & 7. nav_undo (r3+b).
  await expectSound('nav_mark', 'r3+x', true);
  const markedOk = await waitUntil(() => w.account.markedIds(2).includes(Number(CHESTS.shipment.id)), 8000, 60);
  t.check('nav_mark marks the nearest chest on HoYoLAB', Boolean(markedOk), w.account.markedIds(2));

  await expectSound('nav_undo', 'r3+b', true);
  const undoneOk = await waitUntil(() => !w.account.markedIds(2).includes(Number(CHESTS.shipment.id)), 8000, 60);
  t.check('nav_undo unmarks the chest on HoYoLAB', Boolean(undoneOk), w.account.markedIds(2));

  // 8. nav_detour (r3+dpad_up).
  await expectSound('nav_detour', 'r3+dpad_up', true);
  t.check('nav_detour starts a quick detour',
    await untilReads(app, 'nav_hud', 'Rẽ nhanh', 3000), await app.read('nav_hud'));
  await app.pressGamepad('r3+l3');
  await untilTargeted(w, CHESTS.shipment, false, 4000);

  // 9. nav_floor (r3+dpad_down): cycles floor and broadcasts lock badge, then unlock cleanly.
  const floorT0 = Date.now();
  await expectSound('nav_floor', 'r3+dpad_down', true);
  let floorLp = null;
  const floorChanged = await waitUntil(async () => {
    const lp = (await app.state()).last_pos;
    if (lp && lp.is_underground) {
      floorLp = lp;
      return true;
    }
    return untilReads(app, 'nav_hud', 'Khác tầng', 400);
  }, 4000, 60);
  t.check('nav_floor triggers floor cycle and HUD feedback', Boolean(floorChanged),
    { lp: floorLp || (await app.state()).last_pos, hud: await app.read('nav_hud') });
  await w.page.send('Page.bringToFront');
  const lockPoll = await waitUntil(
    () => w.link.log.find((e) =>
      e.path.startsWith('/poll') && e.done && e.done >= floorT0 && e.reply
      && (/"manual_floor_locked"\s*:\s*true/.test(e.reply)
        || (e.reply.includes('MANUAL_FLOOR_LOCK_UPDATED') && /"locked"\s*:\s*true/.test(e.reply)))),
    4000,
    30,
  );
  const badgeBudget = lockPoll ? Math.max(200, 4000 - (Date.now() - lockPoll.done)) : 4000;
  const badgeVisible = await untilPage(
    w.page,
    "Boolean(document.querySelector('#gh-manual-lock-badge')?.checkVisibility())",
    badgeBudget,
    'manual floor lock badge visible',
  ).catch(() => false);
  t.check('nav_floor shows the manual floor lock badge on the web map', Boolean(badgeVisible));
  if (badgeVisible) {
    const unlockLog = w.link.log.length;
    const unlockT0 = Date.now();
    await click(w.page, '#gh-manual-lock-badge');
    let sent = await waitUntil(
      () => w.link.requests('/nav_command', unlockLog).find((r) => r.status === 200 && r.body && r.body.action === 'unlock_manual_floor'),
      2000,
      40,
    );
    if (!sent && await w.page.eval("Boolean(document.querySelector('#gh-manual-lock-badge')?.checkVisibility())")) {
      await click(w.page, '#gh-manual-lock-badge');
      sent = await waitUntil(
        () => w.link.requests('/nav_command', unlockLog).find((r) => r.status === 200 && r.body && r.body.action === 'unlock_manual_floor'),
        2000,
        40,
      );
    }
    const unlockPoll = await waitUntil(
      () => w.link.log.find((e) =>
        e.path.startsWith('/poll') && e.done && e.done >= unlockT0 && e.reply
        && e.reply.includes('MANUAL_FLOOR_LOCK_UPDATED') && /"locked"\s*:\s*false/.test(e.reply)),
      2000,
      30,
    );
    const unlockBase = (unlockPoll && unlockPoll.done) || (sent && sent.t) || Date.now();
    const releaseBudget = Math.max(200, 4000 - (Date.now() - unlockBase));
    await untilPage(w.page, "!document.querySelector('#gh-manual-lock-badge')?.checkVisibility()", releaseBudget, 'floor lock badge cleared');
  }

  // 10. nav_layout (l3+y).
  const layoutAt = Date.now();
  await app.pressGamepad('l3+y');
  const layoutOn = await app.until((s) => s.ui && s.ui.nav_edit_mode === true, 3000, 'layout edit mode ON');
  t.check('nav_layout toggles HUD layout edit mode ON', Boolean(layoutOn));
  await waitUntil(() => Date.now() - layoutAt >= 180, 400, 20);
  await app.pressGamepad('l3+y');
  await app.until((s) => s.ui && s.ui.nav_edit_mode === false, 3000, 'layout edit mode OFF');

  // 11. radar_toggle (l3+rb).
  const radarAt = Date.now();
  await app.pressGamepad('l3+rb');
  const radarOn = await untilSurface(app, 'radar', (s) => Boolean(s), 4000, 'radar overlay shown by controller');
  t.check('radar_toggle shows the Radar overlay', Boolean(radarOn), radarOn);
  await waitUntil(() => Date.now() - radarAt >= 180, 400, 20);
  await app.pressGamepad('l3+rb');
  await untilSurface(app, 'radar', (s) => !s, 3000, 'radar overlay hidden by controller');

  // 12. nav_toggle (l3+lb).
  const toggleAt = Date.now();
  await app.pressGamepad('l3+lb');
  const hudHidden = await untilSurface(app, 'nav_hud', (s) => !s, 2500, 'Mini-HUD hidden by controller');
  t.check('nav_toggle hides the Mini-HUD and shows toast',
    Boolean(hudHidden) && await untilReads(app, 'toast', 'Đã tắt Mini-HUD', 2500));
  await waitUntil(() => Date.now() - toggleAt >= 180, 400, 20);
  await app.pressGamepad('l3+lb');
  if (!await waitUntil(async () => Boolean(await overlay(app, 'nav_hud')), 2000, 50)) {
    await walk(app, 110, 114, 2);
    await untilSurface(app, 'nav_hud', (s) => Boolean(s), 3000, 'Mini-HUD restored');
  }

  // 13. switch (r3+view).
  const swMark = app.mark();
  await app.pressGamepad('r3+view');
  const swEv = await app.waitEvent((e) => e.ev === 'focus' && e.window === 'browser', 2500, 'switch to browser', swMark);
  t.check('switch moves desktop focus to the browser', swEv.window === 'browser', swEv);
  await app.desktop({ focus: 'game', browser_open: true });
  await app.until((s) => s.gamepad && s.gamepad.foreground_active === true, 3000, 'gamepad active again');

  // 14. debug (lt+dpad_up via real analog LT trigger) must finish writing 03_report.json.
  const diagBefore = diagFolders(app);
  await app.pressGamepad('lt+dpad_up');
  const newDiagFolder = await waitUntil(
    () => diagFolders(app).find((f) => !diagBefore.includes(f) && existsSync(join(app.roaming, 'diagnostics', f, '03_report.json'))),
    6000,
    80,
  );
  t.check('debug writes a completed diagnostic snapshot folder with 03_report.json', Boolean(newDiagFolder), diagFolders(app));

  // 15-17. route_next (r3+dpad_right), route_prev (r3+dpad_left), route_stop (l3+b).
  const routePage = await openRoutePage(w, 'import');
  await importRoute(routePage, [fixture('mora_line.json')], 'Mora Line');
  await backToGame(w, routePage);
  await app.until((s) => s.gamepad && s.gamepad.foreground_active === true, 3000, 'gamepad active after route import');
  const routeLoaded = (await app.http('GET', '/route')).body;
  t.check('precondition: 2-section Mora Line route loaded',
    Boolean(routeLoaded && routeLoaded.active === true && routeLoaded.section_count === 2), routeLoaded);

  await expectSound('route_next', 'r3+dpad_right', true);
  const onS2 = await waitUntil(async () => (await app.http('GET', '/route')).body.active_section === 1, 4000, 60);
  await untilRead(app, 'nav_hud', /S2\/2/, 2500, 'HUD on section 2');
  await untilBar(w, 'S2/2 0/2');
  t.check('route_next advances to section 2 on HUD and web', Boolean(onS2));

  await expectSound('route_prev', 'r3+dpad_left', true);
  const onS1 = await waitUntil(async () => (await app.http('GET', '/route')).body.active_section === 0, 4000, 60);
  await untilRead(app, 'nav_hud', /S[1l]\/2/, 2500, 'HUD on section 1');
  await untilBar(w, 'S1/2 0/3');
  t.check('route_prev returns to section 1 on HUD and web', Boolean(onS1));

  await expectSound('route_stop', 'l3+b', true);
  const stopped = await waitUntil(async () => !(await app.http('GET', '/route')).body.active, 4000, 60);
  await untilRead(app, 'nav_hud', /Route/, 2500, 'HUD reports route stopped');
  await untilNoRoute(w);
  t.check('route_stop stops the active route', Boolean(stopped));
}
