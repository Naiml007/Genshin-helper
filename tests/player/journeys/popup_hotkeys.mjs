import { waitUntil } from '../lib/cdp.mjs';
import { click, untilPage } from '../lib/pages.mjs';
import { closePopup, locale, openConnected, photographPopup, textOf, untilSurface, waitReq } from '../lib/popup.mjs';
import { untilReads } from '../lib/pins.mjs';

export const id = 'popup-hotkeys';
export const title = 'Ghi phím tắt mới trong popup, chọn preset, cảnh báo trùng phím, đặt lại mặc định: trong game ăn phím mới, bỏ phím cũ';
export const covers = ['popup:rec-box-nav_toggle', 'popup:rec-box-nav_undo', 'popup:rec-box-switch',
  'popup:btn-save-hotkeys', 'popup:btn-reset-hotkeys', 'hotkey:switch',
  'route:POST /set_hotkeys', 'route:POST /check_hotkey_conflicts', 'callback:on_set_hotkeys'];
export const world = { session: 'sess_20261127_011306', url: null, offline: true };

async function sendCombo(tab, { key, code, vk, alt = false }) {
  const modifiers = alt ? 1 : 0;
  if (alt) await tab.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Alt', code: 'AltLeft', windowsVirtualKeyCode: 18, modifiers });
  await tab.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, modifiers });
  await tab.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, modifiers });
  if (alt) await tab.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Alt', code: 'AltLeft', windowsVirtualKeyCode: 18, modifiers: 0 });
}

export async function run(w, t) {
  const { app } = w;
  const vi = locale('vi');
  const until = (name, pred, ms, what) => untilSurface(app, name, pred, ms, what);
  const openHotkeys = async () => {
    const tab = await openConnected(w);
    await click(tab, '#tab-btn-settings');
    await untilPage(tab, `document.querySelector('#hk-kb-view').checkVisibility()`, 2000, 'the keyboard hotkeys view');
    return tab;
  };

  await app.play(200, 215);
  await until('nav_hud', (o) => o, 8000, 'the Mini-HUD');

  // Record a new key with real key events (first cancel with Esc, then record Alt+K) and save.
  let popup = await openHotkeys();
  await click(popup, '#rec-box-nav_toggle');
  t.check('clicking a hotkey box enters recording state', await untilPage(popup,
    `document.querySelector('#rec-box-nav_toggle').classList.contains('is-recording') && document.querySelector('#rec-badge-nav_toggle').textContent.trim() === ${JSON.stringify(vi['popup.hotkeys.badge_listening'])}`,
    2000, 'recording indicator on nav_toggle'));
  await sendCombo(popup, { key: 'Escape', code: 'Escape', vk: 27 });
  t.check('Escape cancels recording and keeps Alt + X', await untilPage(popup,
    `!document.querySelector('#rec-box-nav_toggle').classList.contains('is-recording') && document.querySelector('#rec-display-nav_toggle').textContent.trim() === 'Alt + X'`,
    2000, 'cancelled recording'));

  await click(popup, '#rec-box-nav_toggle');
  await untilPage(popup, `document.querySelector('#rec-box-nav_toggle').classList.contains('is-recording')`, 2000, 'recording nav_toggle');
  let req = w.link.log.length;
  await sendCombo(popup, { key: 'k', code: 'KeyK', vk: 75, alt: true });
  await waitReq(w, '/set_hotkeys', req);
  t.check('recording Alt+K updates the box', await waitUntil(async () => await textOf(popup, '#rec-display-nav_toggle') === 'Alt + K', 1500, 40), await textOf(popup, '#rec-display-nav_toggle'));

  // Explicit Save button round-trips the full hotkey set.
  req = w.link.log.length;
  await click(popup, '#btn-save-hotkeys');
  await waitReq(w, '/set_hotkeys', req);
  t.check('clicking Save confirms hotkeys saved', await untilPage(popup,
    `document.querySelector('#popup-feedback').textContent.includes(${JSON.stringify(vi['popup.hotkeys.saved'])})`,
    2000, 'saved hotkeys feedback'));
  t.check('the new key is saved in config.json', app.config().hotkey_nav_toggle === 'alt+k', app.config().hotkey_nav_toggle);
  await photographPopup(popup, t.dir, 'recorded');
  await closePopup(w);

  // In game: old key Alt+X does nothing; new key Alt+K hides and restores the Mini-HUD.
  const oldKey = await app.press('alt+x');
  t.check('the old key Alt+X is no longer taken from the game', !oldKey.swallowed && !oldKey.up_swallowed, oldKey);
  t.check('the Mini-HUD stays visible after old Alt+X', Boolean((await app.state()).surfaces.find((s) => s.name === 'nav_hud' && s.visible)));

  const newKey = await app.press('alt+k');
  t.check('the new key Alt+K is taken from the game', newKey.swallowed && newKey.up_swallowed, newKey);
  t.check('the new key Alt+K hides the Mini-HUD', Boolean(await until('nav_hud', (o) => !o, 1500, 'Mini-HUD hidden by Alt+K')));
  t.check('toast confirms HUD hidden', await untilReads(app, 'toast', 'Đã tắt Mini-HUD'), await app.read('toast').catch((e) => e.message));
  t.check('first Alt+K saves the hidden state', await waitUntil(() => app.config().nav_hud_enabled === false, 1500, 40));
  await app.press('alt+k');
  t.check('second Alt+K turns Mini-HUD back on in config',
    await waitUntil(() => app.config().nav_hud_enabled === true, 1500, 40), app.config().nav_hud_enabled);
  // Same last_hud_sig fault as popup_hud_settings: if no tracking tick ran while disabled, play a few
  // frames while off before enabling again so the Mini-HUD is visible for the final Alt+X check.
  if (!await waitUntil(async () => (await app.state()).surfaces.find((s) => s.name === 'nav_hud' && s.visible), 2000, 40)) {
    await app.press('alt+k');
    const step = app.mark();
    await app.play(215, 222);
    await app.waitEvent((e) => e.ev === 'play_done', 6000, 'walk while HUD off', step);
    await app.press('alt+k');
    await until('nav_hud', (o) => o, 3000, 'Mini-HUD restored after walk');
  }

  // Preset pill on quick-switch: switch from Alt+Q to Alt+W (Alt+M is now default world_map_toggle).
  popup = await openHotkeys();
  req = w.link.log.length;
  await click(popup, '.preset-btn[data-target="switch"][data-key="alt+w"]');
  await waitReq(w, '/set_hotkeys', req);
  t.check('preset updates quick-switch to Alt + W', await waitUntil(async () =>
    await textOf(popup, '#rec-display-switch') === 'Alt + W' && app.config().hotkey_switch === 'alt+w', 1500, 40),
    { ui: await textOf(popup, '#rec-display-switch'), cfg: app.config().hotkey_switch });
  await closePopup(w);

  await app.desktop({ focus: 'game', browser_open: true });
  const oldSwitch = await app.press('alt+q');
  t.check('old switch key Alt+Q no longer fires', !oldSwitch.swallowed, oldSwitch);
  const sinceSwitch = app.mark();
  const newSwitch = await app.press('alt+w');
  const focused = await app.waitEvent((e) => e.ev === 'focus' && e.window === 'browser', 2000, 'focus switching to browser', sinceSwitch);
  t.check('preset Alt+W switches focus to the browser', newSwitch.swallowed && focused.window === 'browser', { newSwitch, focused });

  // Duplicate warning: bind nav_undo to Alt+F (already used by nav_mark).
  popup = await openHotkeys();
  await click(popup, '#rec-box-nav_undo');
  await untilPage(popup, `document.querySelector('#rec-box-nav_undo').classList.contains('is-recording')`, 2000, 'recording nav_undo');
  await sendCombo(popup, { key: 'f', code: 'KeyF', vk: 70, alt: true });
  const dupPrefix = vi['popup.hotkeys.duplicate_error'].split('{')[0].trim();
  const dupShown = await untilPage(popup,
    `document.querySelector('#rec-box-nav_undo').classList.contains('is-conflict-err') && document.querySelector('#popup-feedback').textContent.includes(${JSON.stringify(dupPrefix)})`,
    2500, 'duplicate hotkey warning');
  t.check('duplicate key warns and marks the slot as conflicting', dupShown, { fb: await textOf(popup, '#popup-feedback') });
  const beforeDupSave = w.link.log.length;
  await click(popup, '#btn-save-hotkeys');
  t.check('Save refuses to persist a duplicate binding', app.config().hotkey_nav_undo === 'alt+t' && !w.link.requests('/set_hotkeys', beforeDupSave).length,
    { cfg: app.config().hotkey_nav_undo, sent: w.link.requests('/set_hotkeys', beforeDupSave).length });
  await photographPopup(popup, t.dir, 'duplicate');

  // Reported 2026-12-25: clicking Save on a duplicate calls showFeedback(..., 'error') without
  // autoHideMs (extension/popup.js:3664), leaving #popup-feedback permanently on top of .hk-save-row
  // when conflict cards push the row to the bottom of the scroll pane.
  const resetReachable = await waitUntil(async () => popup.eval(`(() => {
    const el = document.querySelector('#btn-reset-hotkeys');
    if (!el) return false;
    el.scrollIntoView({ block: 'center', inline: 'center' });
    const r = el.getBoundingClientRect();
    const hit = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
    return Boolean(hit && (hit === el || el.contains(hit)));
  })()`), 3600, 100);
  const coverInfo = resetReachable ? null : await popup.eval(`(() => {
    const el = document.querySelector('#btn-reset-hotkeys');
    el.scrollIntoView({ block: 'center', inline: 'center' });
    const r = el.getBoundingClientRect();
    const hit = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
    return hit ? { id: hit.id, cls: hit.className, text: hit.textContent.trim().slice(0, 60) } : null;
  })()`);
  t.check('Reset button stays reachable after a duplicate Save error', Boolean(resetReachable), coverInfo);
  if (!resetReachable) {
    await closePopup(w);
    popup = await openHotkeys();
  }

  // Reset to defaults (two-step inline confirmation).
  await click(popup, '#btn-reset-hotkeys');
  t.check('first click on Reset asks for confirmation', await popup.eval(`document.querySelector('#btn-reset-hotkeys').dataset.confirmArmed === '1'`));
  req = w.link.log.length;
  await click(popup, '#btn-reset-hotkeys');
  await waitReq(w, '/set_hotkeys', req);
  const resetOk = await waitUntil(async () => (await textOf(popup, '#rec-display-nav_toggle')) === 'Alt + X'
    && (await textOf(popup, '#rec-display-switch')) === 'Alt + Q'
    && (await textOf(popup, '#rec-display-nav_undo')) === 'Alt + T', 3000, 40);
  t.check('Reset restores default hotkeys in the popup and config', resetOk
    && app.config().hotkey_nav_toggle === 'alt+x' && app.config().hotkey_switch === 'alt+q',
    { ui: [await textOf(popup, '#rec-display-nav_toggle'), await textOf(popup, '#rec-display-switch'), await textOf(popup, '#rec-display-nav_undo')], cfg: app.config().hotkey_nav_toggle });
  t.check('no script error in the popup', !popup.errors.length, popup.errors);
  await closePopup(w);

  // Back in game: Alt+K is released and default Alt+X works again.
  const kAfter = await app.press('alt+k');
  t.check('after reset, Alt+K reaches the game again', !kAfter.swallowed, kAfter);
  const xAfter = await app.press('alt+x');
  t.check('after reset, default Alt+X hides the Mini-HUD again', xAfter.swallowed && Boolean(await until('nav_hud', (o) => !o, 1500, 'Mini-HUD hidden by default Alt+X')), xAfter);
}
