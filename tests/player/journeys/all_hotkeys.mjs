import { existsSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { waitUntil } from '../lib/cdp.mjs';
import { click, untilPage } from '../lib/pages.mjs';
import { CHESTS, overlay, startAtChests, untilReads, untilTargeted } from '../lib/pins.mjs';
import { closePopup, openConnected, photographPopup, untilSurface } from '../lib/popup.mjs';
import { backToGame, fixture, importRoute, openRoutePage, walk } from '../lib/routes.mjs';

export const id = 'all-hotkeys';
export const title = 'Ghi và lưu phím tắt mới cho đủ 17 hành động trong 1 lần mở popup, rồi kiểm tra trong game: mỗi phím mới thực hiện đúng chức năng, mỗi phím cũ đi xuyên vào game';
export const covers = [
  'popup:rec-box-switch', 'popup:rec-box-debug',
  'popup:rec-box-nav_mark', 'popup:rec-box-nav_undo',
  'popup:rec-box-nav_next', 'popup:rec-box-nav_unlock',
  'popup:rec-box-nav_guide', 'popup:rec-box-nav_guide_next',
  'popup:rec-box-nav_detour', 'popup:rec-box-nav_floor',
  'popup:rec-box-nav_toggle', 'popup:rec-box-radar_toggle',
  'popup:rec-box-world_map_toggle',
  'popup:rec-box-route_prev', 'popup:rec-box-route_next',
  'popup:rec-box-route_stop', 'popup:rec-box-nav_layout',
  'popup:btn-save-hotkeys',
  'route:POST /set_hotkeys', 'callback:on_set_hotkeys', 'event:HOTKEY_UPDATED',
];
export const world = { session: 'sess_20261127_011306', account: {}, frames: 'full' };

// 17 Alt+<key> bindings completely disjoint from all 17 defaults.
const ACTIONS = [
  { act: 'switch', oldKey: 'alt+q', newKey: 'alt+a', letter: 'a' },
  { act: 'debug', oldKey: 'alt+f12', newKey: 'alt+c', letter: 'c' },
  { act: 'nav_mark', oldKey: 'alt+f', newKey: 'alt+d', letter: 'd' },
  { act: 'nav_undo', oldKey: 'alt+t', newKey: 'alt+g', letter: 'g' },
  { act: 'nav_next', oldKey: 'alt+e', newKey: 'alt+i', letter: 'i' },
  { act: 'nav_unlock', oldKey: 'alt+f2', newKey: 'alt+j', letter: 'j' },
  { act: 'nav_guide', oldKey: 'alt+h', newKey: 'alt+k', letter: 'k' },
  { act: 'nav_guide_next', oldKey: 'alt+n', newKey: 'alt+l', letter: 'l' },
  { act: 'nav_detour', oldKey: 'alt+v', newKey: 'alt+z', letter: 'z' },
  { act: 'nav_floor', oldKey: 'alt+b', newKey: 'alt+o', letter: 'o' },
  { act: 'nav_toggle', oldKey: 'alt+x', newKey: 'alt+p', letter: 'p' },
  { act: 'radar_toggle', oldKey: 'alt+`', newKey: 'alt+r', letter: 'r' },
  { act: 'world_map_toggle', oldKey: 'alt+m', newKey: 'alt+f8', key: 'F8', code: 'F8', vk: 119, wantDisp: 'Alt + F8' },
  { act: 'route_prev', oldKey: 'alt+f5', newKey: 'alt+s', letter: 's' },
  { act: 'route_next', oldKey: 'alt+f6', newKey: 'alt+u', letter: 'u' },
  { act: 'route_stop', oldKey: 'alt+f7', newKey: 'alt+w', letter: 'w' },
  { act: 'nav_layout', oldKey: 'alt+f3', newKey: 'alt+y', letter: 'y' },
];

async function sendAltKey(tab, item) {
  const key = item.key || item.letter;
  const vk = item.vk || item.letter.toUpperCase().charCodeAt(0);
  const code = item.code || `Key${item.letter.toUpperCase()}`;
  await tab.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Alt', code: 'AltLeft', windowsVirtualKeyCode: 18, modifiers: 1 });
  await tab.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, modifiers: 1 });
  await tab.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, modifiers: 1 });
  await tab.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Alt', code: 'AltLeft', windowsVirtualKeyCode: 18, modifiers: 0 });
}

function diagFolders(app) {
  const dir = join(app.roaming, 'diagnostics');
  return existsSync(dir) ? readdirSync(dir).filter((f) => /^diag_/.test(f) && !f.endsWith('.zip')) : [];
}

export async function run(w, t) {
  const { app } = w;
  await startAtChests(w);

  // 1. Record all 17 new bindings in a single popup visit and click Save.
  const popup = await openConnected(w);
  await click(popup, '#tab-btn-settings');
  await untilPage(popup, `document.querySelector('#hk-kb-view').checkVisibility()`, 3000, 'keyboard hotkeys tab');

  for (const item of ACTIONS) {
    const { act } = item;
    const boxSel = `#rec-box-${act}`;
    await click(popup, boxSel);
    await untilPage(popup, `document.querySelector(${JSON.stringify(boxSel)}).classList.contains('is-recording')`, 2500, `recording ${act}`);
    await sendAltKey(popup, item);
    const wantDisp = item.wantDisp || `Alt + ${item.letter.toUpperCase()}`;
    await untilPage(popup, `document.querySelector('#rec-display-${act}').textContent.trim() === ${JSON.stringify(wantDisp)}`, 3000, `${act} set to ${wantDisp}`);
  }

  const saveReq = w.link.log.length;
  await click(popup, '#btn-save-hotkeys');
  const saved = await waitUntil(
    () => w.link.requests('/set_hotkeys', saveReq).some((r) => r.status === 200 && r.body && r.body.hotkey_nav_layout === 'alt+y'),
    8000,
    40,
  );
  const allSaved = await waitUntil(
    () => {
      const c = app.config();
      return ACTIONS.every(({ act, newKey }) => c[`hotkey_${act}`] === newKey);
    },
    5000,
    40,
  );
  const cfg = app.config();
  t.check('all 17 newly recorded hotkeys save to config.json in one popup visit', Boolean(saved && allSaved),
    ACTIONS.filter(({ act, newKey }) => cfg[`hotkey_${act}`] !== newKey).map(({ act }) => [act, cfg[`hotkey_${act}`]]));
  await photographPopup(popup, t.dir, 'all_bindings');
  await closePopup(w);

  // Helper: confirm old key reaches the game untouched, and new key is swallowed.
  const checkOldPasses = async (act, oldKey) => {
    const r = await app.press(oldKey);
    t.check(`${act}: old key ${oldKey} passes through to the game`, !r.swallowed && !r.up_swallowed, r);
  };
  const pressNew = async (act, newKey) => {
    const r = await app.press(newKey);
    t.check(`${act}: new key ${newKey} is intercepted by the app`, r.swallowed && r.up_swallowed, r);
    return r;
  };

  await app.desktop({ focus: 'game', browser_open: true });

  // 2. nav_next (alt+e -> alt+i): locks the nearest chest.
  await checkOldPasses('nav_next', 'alt+e');
  await pressNew('nav_next', 'alt+i');
  await untilTargeted(w, CHESTS.shipment, true, 5000);
  const lockedNav = (await app.state()).nav;
  t.check('nav_next (alt+i) locks the shown chest on HUD and web',
    Boolean(lockedNav.locked_target_id || lockedNav.user_locked_id), lockedNav);

  // 3. nav_unlock (alt+f2 -> alt+j): unlocks the locked chest.
  await checkOldPasses('nav_unlock', 'alt+f2');
  await pressNew('nav_unlock', 'alt+j');
  await untilTargeted(w, CHESTS.shipment, false, 5000);
  const unlockedNav = (await app.state()).nav;
  t.check('nav_unlock (alt+j) unlocks the chest target',
    !unlockedNav.locked_target_id && !unlockedNav.user_locked_id, unlockedNav);

  // 4. nav_guide (alt+h -> alt+k) & 5. nav_guide_next (alt+n -> alt+l).
  await checkOldPasses('nav_guide', 'alt+h');
  await pressNew('nav_guide', 'alt+k');
  const guideOpened = await untilSurface(app, 'nav_hud', (s) => s && s.h > 300, 3000, 'guide card opened by alt+k');
  t.check('nav_guide (alt+k) opens the pin guide card', Boolean(guideOpened), guideOpened);

  await checkOldPasses('nav_guide_next', 'alt+n');
  await pressNew('nav_guide_next', 'alt+l');
  t.check('nav_guide_next (alt+l) cycles or announces no other guide',
    await untilReads(app, 'nav_hud', 'Ghim này không có gợi ý hướng dẫn khác', 3000), await app.read('nav_hud'));
  // Close guide card (zoom then close).
  await app.press('alt+k');
  await app.press('alt+k');
  await untilSurface(app, 'nav_hud', (s) => s && s.h < 250, 3000, 'guide card closed');

  // 6. nav_mark (alt+f -> alt+d) & 7. nav_undo (alt+t -> alt+g).
  await checkOldPasses('nav_mark', 'alt+f');
  await pressNew('nav_mark', 'alt+d');
  const markedOk = await waitUntil(() => w.account.markedIds(2).includes(Number(CHESTS.shipment.id)), 8000, 60);
  t.check('nav_mark (alt+d) marks the nearest chest on HoYoLAB', Boolean(markedOk), w.account.markedIds(2));

  await checkOldPasses('nav_undo', 'alt+t');
  await pressNew('nav_undo', 'alt+g');
  const undoneOk = await waitUntil(() => !w.account.markedIds(2).includes(Number(CHESTS.shipment.id)), 8000, 60);
  t.check('nav_undo (alt+g) unmarks the chest on HoYoLAB', Boolean(undoneOk), w.account.markedIds(2));

  // 8. nav_detour (alt+v -> alt+z): quick detour locks nearest chest, then unlock with alt+j.
  await checkOldPasses('nav_detour', 'alt+v');
  await pressNew('nav_detour', 'alt+z');
  t.check('nav_detour (alt+z) starts a quick detour',
    await untilReads(app, 'nav_hud', 'Rẽ nhanh', 3000), await app.read('nav_hud'));
  await app.press('alt+j');
  await untilTargeted(w, CHESTS.shipment, false, 4000);

  // 9. nav_floor (alt+b -> alt+o): manual floor cycle/announce (sound + floor switch / HUD feedback).
  await checkOldPasses('nav_floor', 'alt+b');
  const floorT0 = Date.now();
  const floorMark = app.mark();
  await pressNew('nav_floor', 'alt+o');
  const tFloorPress = Date.now() - floorT0;
  const floorBeep = await app.waitEvent((e) => e.ev === 'sound', 2500, 'nav_floor sound cue', floorMark);
  const tFloorSound = floorBeep ? Date.now() - floorT0 : null;
  let floorLp = null;
  const floorChanged = await waitUntil(async () => {
    const lp = (await app.state()).last_pos;
    if (lp && lp.is_underground) {
      floorLp = lp;
      return true;
    }
    return untilReads(app, 'nav_hud', 'Khác tầng', 400);
  }, 4000, 60);
  const tFloorApp = floorChanged ? Date.now() - floorT0 : null;
  t.check('nav_floor (alt+o) triggers floor cycle and HUD floor feedback', Boolean(floorBeep && floorChanged),
    { lp: floorLp || (await app.state()).last_pos, hud: await app.read('nav_hud') });
  // Unlock manual floor so subsequent checks stay on the real surface floor.
  await w.page.send('Page.bringToFront');
  // Long-polls open before alt+o complete with the lock reply, so filter by reply time (`e.done`).
  const lockPoll = await waitUntil(
    () => w.link.log.find((e) =>
      e.path.startsWith('/poll') && e.done && e.done >= floorT0 && e.reply
      && (/"manual_floor_locked"\s*:\s*true/.test(e.reply)
        || (e.reply.includes('MANUAL_FLOOR_LOCK_UPDATED') && /"locked"\s*:\s*true/.test(e.reply)))),
    4000,
    30,
  );
  const tFloorPollDone = lockPoll ? lockPoll.done - floorT0 : null;
  // Count the 4000 ms page deadline from the moment the app's lock reply left the app.
  const badgeBudget = lockPoll ? Math.max(200, 4000 - (Date.now() - lockPoll.done)) : 4000;
  let tFloorPage = null;
  const badgeVisible = await waitUntil(async () => {
    const vis = await w.page.eval("Boolean(document.querySelector('#gh-manual-lock-badge')?.checkVisibility())");
    if (vis) tFloorPage = Date.now() - floorT0;
    return vis;
  }, badgeBudget, 40);
  const pageAfterPoll = (lockPoll && tFloorPage !== null) ? tFloorPage - tFloorPollDone : null;
  t.note('nav_floor lock, ms (press, sound, app, pollDone, page, pageAfterPoll)',
    [tFloorPress, tFloorSound, tFloorApp, tFloorPollDone, tFloorPage, pageAfterPoll].join(', '));
  if (!badgeVisible) {
    throw new Error(`page: no sign of floor lock within 4000 ms after poll reply (pollDone=${tFloorPollDone} ms)`);
  }
  const unlock = w.link.log.length;
  const unlockT0 = Date.now();
  await click(w.page, '#gh-manual-lock-badge');
  let sent = await waitUntil(
    () => w.link.requests('/nav_command', unlock).find((r) => r.status === 200 && r.body && r.body.action === 'unlock_manual_floor'),
    2000,
    40,
  );
  if (!sent && await w.page.eval("Boolean(document.querySelector('#gh-manual-lock-badge')?.checkVisibility())")) {
    await click(w.page, '#gh-manual-lock-badge');
    sent = await waitUntil(
      () => w.link.requests('/nav_command', unlock).find((r) => r.status === 200 && r.body && r.body.action === 'unlock_manual_floor'),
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
  await untilPage(w.page, "!document.querySelector('#gh-manual-lock-badge')?.checkVisibility()", releaseBudget, 'floor lock released');

  // 10. nav_layout (alt+f3 -> alt+y): toggles HUD layout edit mode on and off.
  await checkOldPasses('nav_layout', 'alt+f3');
  await pressNew('nav_layout', 'alt+y');
  const layoutOn = await app.until((s) => s.ui && s.ui.nav_edit_mode === true, 3000, 'layout edit mode ON');
  t.check('nav_layout (alt+y) enters HUD layout edit mode', Boolean(layoutOn));
  await app.press('alt+y');
  await app.until((s) => s.ui && s.ui.nav_edit_mode === false, 3000, 'layout edit mode OFF');

  // 11. radar_toggle (alt+` -> alt+r): toggles Radar overlay visible then hidden.
  await checkOldPasses('radar_toggle', 'alt+`');
  await pressNew('radar_toggle', 'alt+r');
  const radarOn = await untilSurface(app, 'radar', (s) => Boolean(s), 4000, 'radar overlay shown by alt+r');
  t.check('radar_toggle (alt+r) shows the Radar overlay', Boolean(radarOn), radarOn);
  await app.press('alt+r');
  await untilSurface(app, 'radar', (s) => !s, 3000, 'radar overlay hidden');

  // 12. nav_toggle (alt+x -> alt+p): hides Mini-HUD with toast, then restores it.
  await checkOldPasses('nav_toggle', 'alt+x');
  await pressNew('nav_toggle', 'alt+p');
  const hudHidden = await untilSurface(app, 'nav_hud', (s) => !s, 2500, 'Mini-HUD hidden by alt+p');
  t.check('nav_toggle (alt+p) hides the Mini-HUD and shows toast',
    Boolean(hudHidden) && await untilReads(app, 'toast', 'Đã tắt Mini-HUD', 2500));
  await app.press('alt+p');
  if (!await waitUntil(async () => Boolean(await overlay(app, 'nav_hud')), 2000, 50)) {
    await app.press('alt+p');
    await walk(app, 110, 114, 2);
    await app.press('alt+p');
    await untilSurface(app, 'nav_hud', (s) => Boolean(s), 3000, 'Mini-HUD restored');
  }

  // 13. switch (alt+q -> alt+a): switches focus to browser, then back to game.
  await checkOldPasses('switch', 'alt+q');
  const swMark = app.mark();
  await pressNew('switch', 'alt+a');
  const swEv = await app.waitEvent((e) => e.ev === 'focus' && e.window === 'browser', 2500, 'switch to browser', swMark);
  t.check('switch (alt+a) switches desktop focus to the browser', swEv.window === 'browser', swEv);
  await app.desktop({ focus: 'game', browser_open: true });

  // 14. debug (alt+f12 -> alt+c): captures a diagnostic session folder.
  await checkOldPasses('debug', 'alt+f12');
  const diagBefore = diagFolders(app);
  await pressNew('debug', 'alt+c');
  const newDiagFolder = await waitUntil(() => diagFolders(app).find((f) => !diagBefore.includes(f)), 6000, 80);
  t.check('debug (alt+c) writes a new diagnostic snapshot folder', Boolean(newDiagFolder), diagFolders(app));

  // 15. world_map_toggle (alt+m -> alt+f8): opens and closes the native World Map.
  await checkOldPasses('world_map_toggle', 'alt+m');
  await pressNew('world_map_toggle', 'alt+f8');
  const wmOpened = await waitUntil(async () => {
    const st = await app.send('wm_state');
    return st && st.open === true ? st : null;
  }, 5000, 60);
  t.check('world_map_toggle (alt+f8) opens the native World Map', Boolean(wmOpened), wmOpened);
  await app.send('wm_set_fg', { fg: true });
  await pressNew('world_map_toggle', 'alt+f8');
  const wmClosed = await waitUntil(async () => {
    const st = await app.send('wm_state');
    return st && st.open === false ? st : null;
  }, 5000, 60);
  t.check('world_map_toggle (alt+f8) closes the native World Map when foreground', Boolean(wmClosed), wmClosed);

  // Route keys. route_next (alt+f6 -> alt+u), route_prev (alt+f5 -> alt+s), route_stop (alt+f7 -> alt+w).
  const routePage = await openRoutePage(w, 'import');
  await importRoute(routePage, [fixture('mora_line.json')], 'Mora Line');
  await backToGame(w, routePage);
  const routeLoaded = (await app.http('GET', '/route')).body;
  t.check('precondition: loaded 2-section Mora Line route for route hotkeys',
    Boolean(routeLoaded && routeLoaded.active === true && routeLoaded.section_count === 2), routeLoaded);

  await checkOldPasses('route_next', 'alt+f6');
  await pressNew('route_next', 'alt+u');
  const onS2 = await waitUntil(async () => (await app.http('GET', '/route')).body.active_section === 1, 4000, 60);
  t.check('route_next (alt+u) advances to section 2', Boolean(onS2));

  await checkOldPasses('route_prev', 'alt+f5');
  await pressNew('route_prev', 'alt+s');
  const onS1 = await waitUntil(async () => (await app.http('GET', '/route')).body.active_section === 0, 4000, 60);
  t.check('route_prev (alt+s) returns to section 1', Boolean(onS1));

  await checkOldPasses('route_stop', 'alt+f7');
  await pressNew('route_stop', 'alt+w');
  const stopped = await waitUntil(async () => !(await app.http('GET', '/route')).body.active, 4000, 60);
  t.check('route_stop (alt+w) stops the active route', Boolean(stopped));
}
