import { waitUntil } from '../lib/cdp.mjs';
import { click, untilPage } from '../lib/pages.mjs';
import { closePopup, locale, openConnected, openPopup, pick, popupIsOpen, shown, textOf } from './popup_opens.mjs';

export const id = 'wish-paimon';
export const title = 'Tab Cầu nguyện ngoại tuyến: hiện trạng thái chưa có cache game, lưu tùy chọn, nút mở đúng trang Paimon.moe';
export const covers = ['popup:tab-btn-wish', 'popup:btn-wish-refresh', 'popup:btn-wish-import', 'popup:btn-wish-switch-game',
  'popup:btn-wish-copy-url', 'popup:btn-wish-open-paimon', 'popup:select-wish-server', 'popup:toggle-wish-auto-save',
  'popup:toggle-wish-inpage-btn', 'popup:btn-paimon-wish', 'popup:btn-paimon-timeline', 'popup:btn-paimon-achievement'];
// Offline browser and stubbed /wish_url so the app never reads a real game cache or wish link.
export const world = { session: 'sess_20261127_011306', url: null, offline: true };

const vi = locale('vi');

async function openWishTab(w, connected = true) {
  await w.page.send('Page.bringToFront');
  await waitUntil(async () => {
    const sw = w.chrome.worker();
    return sw && await sw.eval(`Boolean(globalThis.chrome && chrome.action && chrome.action.openPopup)`);
  }, 10000, 50);
  let popup;
  for (let attempt = 0; attempt < 3; attempt++) {
    try {
      popup = connected ? await openConnected(w) : await openPopup(w);
      break;
    } catch (e) {
      if (attempt === 2 || !/openPopup|Failed to open popup/i.test(String(e && e.message))) throw e;
      await waitUntil(async () => !(await popupIsOpen(w)), 2000, 40);
      await w.page.send('Page.bringToFront');
      await w.page.eval('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
    }
  }
  await click(popup, '#tab-btn-wish');
  await untilPage(popup, `!document.querySelector('#tab-panel-wish').hidden`, 3000, 'the Wish tab');
  return popup;
}

async function paimonTargets(w) {
  const { targetInfos } = await w.chrome.browser.send('Target.getTargets');
  return targetInfos.filter((x) => x.type === 'page' && x.url.startsWith('https://paimon.moe'));
}

export async function run(w, t) {
  // Never probe the host machine's real Genshin install or wish cache.
  w.link.answer('/wish_url', { ok: false, error_code: 'game_not_found', game_found: false, cache_found: false, game_running: false });

  // State 1: no game found on disk.
  let popup = await openWishTab(w);
  t.check('shows no-game cache pill', await untilPage(popup, `document.querySelector('#wish-cache-text').textContent.trim() === ${JSON.stringify(vi['popup.wish.cache_no_game'])} && document.querySelector('#wish-cache-pill').classList.contains('is-warn')`, 4000, 'the no-game pill'));
  await click(popup, '#btn-wish-import');
  t.check('import without a game shows the recovery hint and marks step 1 failed', await untilPage(popup, `(() => {
    const row = document.querySelector('#wish-recovery-row');
    const txt = document.querySelector('#wish-recovery-text').textContent.trim();
    const step = document.querySelector('.wish-step[data-wish-step="cache"]');
    const sw = document.querySelector('#btn-wish-switch-game');
    return !row.hidden && txt === ${JSON.stringify(vi['popup.wish.err_game_not_found'])} && step.classList.contains('is-error') && sw.hidden;
  })()`, 4000, 'the game-not-found recovery message'));

  // State 2: game found and running, wish history not opened yet.
  w.link.answer('/wish_url', { ok: false, error_code: 'cache_not_found', game_found: true, cache_found: false, game_running: true });
  const reqBefore = w.link.log.length;
  await click(popup, '#btn-wish-refresh');
  t.check('refresh asks /wish_url and updates the pill to need-history', await untilPage(popup, `document.querySelector('#wish-cache-text').textContent.trim() === ${JSON.stringify(vi['popup.wish.cache_need_history'])}`, 4000, 'the need-history pill')
    && w.link.requests('/wish_url', reqBefore).some((r) => r.body && r.body.action === 'status'));

  const copyReqBefore = w.link.log.length;
  await click(popup, '#btn-wish-copy-url');
  t.check('copy without a cache shows recovery hint and Switch to Game button', await untilPage(popup, `(() => {
    const row = document.querySelector('#wish-recovery-row');
    const txt = document.querySelector('#wish-recovery-text').textContent.trim();
    const sw = document.querySelector('#btn-wish-switch-game');
    return !row.hidden && txt === ${JSON.stringify(vi['popup.wish.err_cache_not_found'])} && !sw.hidden;
  })()`, 4000, 'the cache-not-found hint with switch-game button')
    && w.link.requests('/wish_url', copyReqBefore).some((r) => r.body && r.body.action === 'extract'));

  const focusSince = w.app.mark();
  await click(popup, '#btn-wish-switch-game');
  await w.app.waitEvent((e) => e.ev === 'focus' && e.window === 'game', 4000, 'focus switching back to the game', focusSince);
  await waitUntil(async () => !await popupIsOpen(w), 5000, 20);
  t.check('Switch to Game focuses the virtual game window', true);

  // Preferences: server, auto-save, in-page button persist across reopening the popup.
  popup = await openWishTab(w);
  const srvBefore = w.link.log.length;
  await pick(popup, '#select-wish-server', 'Europe');
  t.check('changing server re-probes /wish_url with that server hint', await waitUntil(() => w.link.requests('/wish_url', srvBefore).some((r) => r.body && r.body.server_hint === 'Europe'), 3000, 40));
  await click(popup, 'label[for="toggle-wish-auto-save"]');
  await click(popup, 'label[for="toggle-wish-inpage-btn"]');
  await closePopup(w);

  popup = await openWishTab(w);
  const prefs = await popup.eval(`({
    server: document.querySelector('#select-wish-server').value,
    autoSave: document.querySelector('#toggle-wish-auto-save').checked,
    inPageBtn: document.querySelector('#toggle-wish-inpage-btn').checked,
  })`);
  t.check('wish preferences persist after reopening the popup', prefs.server === 'Europe' && prefs.autoSave === true && prefs.inPageBtn === false, prefs);
  t.check('no script error in the popup', !popup.errors.length, popup.errors);
  await closePopup(w);

  // Shortcut buttons open the exact Paimon.moe paths (host-blocked offline, never hits the network).
  for (const [sel, path] of [
    ['#btn-wish-open-paimon', '/wish/import'],
    ['#btn-paimon-wish', '/wish'],
    ['#btn-paimon-timeline', '/timeline'],
    ['#btn-paimon-achievement', '/achievement'],
  ]) {
    popup = await openWishTab(w);
    await click(popup, sel);
    await waitUntil(async () => !await popupIsOpen(w), 5000, 20);
    const expected = `https://paimon.moe${path}`;
    const hit = await waitUntil(async () => (await paimonTargets(w)).find((x) => x.url === expected), 5000, 40);
    t.check(`${sel} opens ${expected}`, Boolean(hit), hit && hit.url);
    if (hit) {
      await w.chrome.browser.send('Target.closeTarget', { targetId: hit.targetId });
      await waitUntil(async () => !(await paimonTargets(w)).some((x) => x.targetId === hit.targetId), 5000, 30);
    }
  }

  // State 3: desktop app offline.
  w.link.answer('/wish_url', undefined);
  await w.app.close();
  popup = await w.openExtensionPage('popup.html');
  await click(popup, '#tab-btn-wish');
  await untilPage(popup, `!document.querySelector('#tab-panel-wish').hidden`, 3000, 'the Wish tab offline');
  t.check('when the app is offline the cache pill says so', await untilPage(popup, `document.querySelector('#wish-cache-text').textContent.trim() === ${JSON.stringify(vi['popup.wish.cache_offline'])} && document.querySelector('#wish-cache-pill').classList.contains('is-err')`, 5000, 'the offline cache pill'));
  t.check('the shortcut buttons stay visible offline', await shown(popup, '#btn-wish-open-paimon') && Boolean(await textOf(popup, '#btn-paimon-wish')));
  await popup.send('Page.close');
}
