import { click, untilPage } from '../lib/pages.mjs';
import { closePopup, flip, locale, openConnected, photographPopup, pick, shown, textOf, waitReq } from '../lib/popup.mjs';

export const id = 'popup-gamepad';
export const title = 'Cài đặt tay cầm: bật/tắt, safe area, biểu tượng nút, bộ an toàn, xóa hết, ghi nút và hủy ghi gọn gàng';
export const covers = ['popup:gp-enabled-toggle', 'popup:gp-safe-area-toggle', 'popup:gp-glyph-select',
  'popup:btn-gp-safe-preset', 'popup:btn-gp-clear-all', 'popup:gp-box-nav_mark', 'popup:gp-box-nav_undo',
  'route:POST /set_gamepad', 'route:POST /gamepad/record/start', 'route:GET /gamepad/record/status',
  'route:POST /gamepad/record/cancel', 'route:POST /check_gamepad_conflicts',
  'callback:on_set_gamepad', 'callback:on_gamepad_record', 'callback:on_check_gamepad_conflicts'];
export const world = { session: 'sess_20261127_011306', url: null, offline: true };

export async function run(w, t) {
  const { app } = w;
  const vi = locale('vi');
  const openGp = async () => {
    const tab = await openConnected(w);
    await click(tab, '#tab-btn-settings');
    await click(tab, '#hk-mode-gp');
    await untilPage(tab, `document.querySelector('#hk-gp-view').checkVisibility()`, 2000, 'the controller view');
    return tab;
  };

  let popup = await openGp();
  t.check('controller support starts off and paused', await popup.eval(`!document.querySelector('#gp-enabled-toggle').checked && document.querySelector('#gp-rec-grid').classList.contains('is-paused')`));

  // Controller support on -> off -> on.
  let req = w.link.log.length;
  await flip(popup, 'gp-enabled-toggle');
  await waitReq(w, '/set_gamepad', req);
  t.check('enabling controller support reaches the app and unpauses the grid', app.config().gamepad.enabled === true
    && await untilPage(popup, `document.querySelector('#gp-enabled-toggle').checked && !document.querySelector('#gp-rec-grid').classList.contains('is-paused')`, 1500, 'active controller grid'),
    app.config().gamepad);

  req = w.link.log.length;
  await flip(popup, 'gp-enabled-toggle');
  await waitReq(w, '/set_gamepad', req);
  t.check('disabling controller support saves false', app.config().gamepad.enabled === false, app.config().gamepad.enabled);

  req = w.link.log.length;
  await flip(popup, 'gp-enabled-toggle');
  await waitReq(w, '/set_gamepad', req);

  // Safe area toggle reaches the app (/set_gamepad + /status) and saves on/off.
  req = w.link.log.length;
  await flip(popup, 'gp-safe-area-toggle');
  await waitReq(w, '/set_gamepad', req);
  const stSafeOn = (await app.http('GET', '/status')).body.gamepad;
  t.check('enabling HUD safe-area reaches the app and saves true',
    app.config().gamepad.hud_safe_area === true && stSafeOn && stSafeOn.hud_safe_area === true,
    { cfg: app.config().gamepad.hud_safe_area, stSafeOn });

  req = w.link.log.length;
  await flip(popup, 'gp-safe-area-toggle');
  await waitReq(w, '/set_gamepad', req);
  t.check('disabling HUD safe-area saves false', app.config().gamepad.hud_safe_area === false, app.config().gamepad.hud_safe_area);

  req = w.link.log.length;
  await flip(popup, 'gp-safe-area-toggle');
  await waitReq(w, '/set_gamepad', req);

  // Safe preset populates bindings and hides onboarding tip.
  req = w.link.log.length;
  await click(popup, '#btn-gp-safe-preset');
  await waitReq(w, '/set_gamepad', req);
  await untilPage(popup, `document.querySelectorAll('#gp-rec-grid .gp-box.is-bound').length >= 6
    && !document.querySelector('#gp-onboarding-tip').checkVisibility()`, 1500, 'safe bindings rendered');
  const boundAfterPreset = await popup.eval(`document.querySelectorAll('#gp-rec-grid .gp-box.is-bound').length`);
  const markBefore = await textOf(popup, '#gp-display-nav_mark');
  t.check('safe preset fills bindings in the popup and config', boundAfterPreset >= 6 && markBefore !== '—'
    && Object.keys(app.config().gamepad.bindings).length >= 6 && !await shown(popup, '#gp-onboarding-tip'),
    { boundAfterPreset, markBefore, cfgKeys: Object.keys(app.config().gamepad.bindings).length });

  // Glyph style changes reach the app and update PlayStation glyph rendering.
  for (const style of ['playstation', 'nintendo', 'xbox']) {
    req = w.link.log.length;
    await pick(popup, '#gp-glyph-select', style);
    await waitReq(w, '/set_gamepad', req);
    t.check(`glyph style "${style}" is saved`, app.config().gamepad.glyph_style === style, app.config().gamepad.glyph_style);
    if (style === 'playstation') {
      await untilPage(popup, `document.querySelector('#gp-rec-grid .gp-ps-glyph') !== null ||
        [...document.querySelectorAll('#gp-rec-grid .recorder-value')].some((e) => /L1|R1|L2|R2|L3|R3|Share|Options/i.test(e.textContent))`,
      1500, 'PlayStation glyphs or labels');
      const psSvgs = await popup.eval(`document.querySelectorAll('#gp-rec-grid .gp-ps-glyph').length`);
      const anyPsLabel = await popup.eval(`[...document.querySelectorAll('#gp-rec-grid .recorder-value')].map((e) => e.textContent).join(' ')`);
      t.check('PlayStation glyph style renders PlayStation symbols or labels', psSvgs > 0 || /L1|R1|L2|R2|L3|R3|Share|Options/i.test(anyPsLabel), { psSvgs, anyPsLabel });
      await photographPopup(popup, t.dir, 'gamepad_ps');
    }
  }

  // Record flow: start -> shows waiting state + polls status -> cancel cleanly via Escape and re-click.
  const startLog = w.link.log.length;
  await click(popup, '#gp-box-nav_mark');
  await waitReq(w, '/gamepad/record/start', startLog);
  t.check('clicking a controller slot enters waiting state', await untilPage(popup,
    `document.querySelector('#gp-box-nav_mark').classList.contains('is-recording')
      && document.querySelector('#gp-display-nav_mark').textContent.trim() === ${JSON.stringify(vi['popup.gamepad.press_btn'])}
      && document.querySelector('#gp-badge-nav_mark').textContent.trim() === ${JSON.stringify(vi['popup.hotkeys.badge_listening'])}`,
    2000, 'gamepad recording waiting state'));
  t.check('the popup polls /gamepad/record/status while waiting', Boolean(await waitReq(w, '/gamepad/record/status', startLog, 'GET', 2000)));
  await photographPopup(popup, t.dir, 'gamepad_recording');

  const cancelLog = w.link.log.length;
  for (const type of ['rawKeyDown', 'keyUp']) {
    await popup.send('Input.dispatchKeyEvent', { type, key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
  }
  await waitReq(w, '/gamepad/record/cancel', cancelLog);
  const statusAfterEsc = (await app.http('GET', '/gamepad/record/status')).body;
  t.check('Escape cancels controller recording and restores the slot', await untilPage(popup,
    `!document.querySelector('#gp-box-nav_mark').classList.contains('is-recording') && document.querySelector('#gp-display-nav_mark').textContent.trim() !== ${JSON.stringify(vi['popup.gamepad.press_btn'])}`,
    2000, 'slot restored after Escape') && statusAfterEsc.record && statusAfterEsc.record.state !== 'listening', statusAfterEsc);

  // Start recording on nav_undo and cancel by clicking the same box again.
  const startUndo = w.link.log.length;
  await click(popup, '#gp-box-nav_undo');
  await waitReq(w, '/gamepad/record/start', startUndo);
  await untilPage(popup, `document.querySelector('#gp-box-nav_undo').classList.contains('is-recording')`, 2000, 'nav_undo recording');
  const cancelUndo = w.link.log.length;
  await click(popup, '#gp-box-nav_undo');
  await waitReq(w, '/gamepad/record/cancel', cancelUndo);
  t.check('clicking the recording slot again cancels cleanly', await untilPage(popup,
    `!document.querySelector('#gp-box-nav_undo').classList.contains('is-recording')`, 2000, 'nav_undo recording cancelled'));

  // Clear all (two-step inline confirmation).
  await click(popup, '#btn-gp-clear-all');
  t.check('first click on Clear all asks for confirmation', await popup.eval(`document.querySelector('#btn-gp-clear-all').dataset.confirmArmed === '1'`));
  req = w.link.log.length;
  await click(popup, '#btn-gp-clear-all');
  await waitReq(w, '/set_gamepad', req);
  await untilPage(popup, `!document.querySelector('#gp-rec-grid .gp-box.is-bound')
    && document.querySelector('#gp-onboarding-tip').checkVisibility()`, 1500, 'cleared controller grid');
  const boundAfterClear = await popup.eval(`document.querySelectorAll('#gp-rec-grid .gp-box.is-bound').length`);
  t.check('Clear all removes every controller binding in UI and config', boundAfterClear === 0
    && Object.keys(app.config().gamepad.bindings).length === 0 && await shown(popup, '#gp-onboarding-tip'),
    { boundAfterClear, cfgBindings: app.config().gamepad.bindings });
  t.check('no script error in the popup', !popup.errors.length, popup.errors);

  // Reopen popup: chosen controller settings persist.
  await closePopup(w);
  popup = await openGp();
  const persisted = await popup.eval(`({
    enabled: document.querySelector('#gp-enabled-toggle').checked,
    safeArea: document.querySelector('#gp-safe-area-toggle').checked,
    glyph: document.querySelector('#gp-glyph-select').value,
    bound: document.querySelectorAll('#gp-rec-grid .gp-box.is-bound').length,
  })`);
  t.check('reopening the popup shows the saved controller settings',
    persisted.enabled === true && persisted.safeArea === true && persisted.glyph === 'xbox' && persisted.bound === 0,
    persisted);
}
