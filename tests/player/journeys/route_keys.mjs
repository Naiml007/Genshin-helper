import { click, pickFiles, untilPage } from '../lib/pages.mjs';
import { walkIntoView } from '../lib/pins.mjs';
import { backToGame, banner, fixture, openRoutePage, openTools, popupSays, untilBar, untilLeadsTo, untilNoRoute, untilRead, waitEventIn, walk } from '../lib/routes.mjs';
import { closePopup, pick } from './popup_opens.mjs';

export const id = 'route-keys';
export const title = 'Chạy tuyến farm: tự qua điểm, đổi đoạn và tắt bật tuyến bằng phím tắt và popup';
export const covers = ['hotkey:route_prev', 'hotkey:route_next', 'hotkey:route_stop', 'popup:btn-route-import',
  'popup:btn-route-pick-file', 'popup:input-route-file', 'popup:select-saved-route', 'popup:btn-route-clear',
  'routes:btn-save-active-top', 'event:ROUTE_UPDATED', 'callback:on_route_command'];
export const world = { session: 'sess_20261127_012040' };

const beeps = (app, since) => app.events.slice(since).filter((e) => e.ev === 'sound');

export async function run(w, t) {
  await walkIntoView(w, 120, 148);

  // A BetterGI file through the popup, kept in the library through the Route page.
  let popup = await openTools(w);
  await click(popup, '#btn-route-import');
  await openFileDialog(popup, '#btn-route-pick-file');
  await pickFiles(popup, '#input-route-file', [fixture('mora_line.json')]);
  t.check('the popup says which route it loaded', await popupSays(popup, /Đã nạp tuyến: Mora Line/));
  await closePopup(w);
  await untilLeadsTo(w.app, 'Spot One');
  const page = await openRoutePage(w, 'library');
  await click(page, '#btn-save-active-top');
  await banner(page, /mora-line/);
  await backToGame(w, page);

  // Sections by key: next, next again wraps around, previous wraps back.
  for (const [key, spot, section, text] of [['alt+f6', 'Spot Four', /S2\/2/, 'S2/2 0/2'], ['alt+f6', 'Spot One', /S[1l]\/2/, 'S1/2 0/3'],
    ['alt+f5', 'Spot Four', /S2\/2/, 'S2/2 0/2'], ['alt+f5', 'Spot One', /S[1l]\/2/, 'S1/2 0/3']]) {
    const since = w.app.mark();
    const t0 = Date.now();
    const { swallowed } = await w.app.press(key);
    await waitEventIn(w.app, (e) => e.ev === 'sound', 3000, `the beep of ${key}`, since, t0);
    await untilRead(w.app, 'nav_hud', section, 2500, `the section after ${key}`);
    await untilLeadsTo(w.app, spot);
    await untilBar(w, text);
    t.check(`${key} goes to ${text.slice(0, 4)} with one beep, unseen by the game`, swallowed && beeps(w.app, since).length === 1, beeps(w.app, since));
  }

  // Farm spots are checked off by reaching them, no key needed.
  let since = w.app.mark();
  await walk(w.app, 149, 214, 1.5);
  await untilBar(w, 'S1/2 2/3');
  t.check('each farm spot beeps once when reached', beeps(w.app, since).length === 2, beeps(w.app, since));
  const way = await untilRead(w.app, 'nav_hud', /\]\s*(\S+)\W+\d+\s?m/, 4000, 'the next waypoint');
  t.check('a waypoint without a name says how to get there in words', !/fly/i.test(way[1]) && /^L/.test(way[1]), way[0]);

  // Stop by key, go on from the popup. Read the brief HUD flash before waiting on the web map poll.
  since = w.app.mark();
  const stopT0 = Date.now();
  await w.app.press('alt+f7');
  await waitEventIn(w.app, (e) => e.ev === 'sound', 3000, 'the beep of Alt+F7', since, stopT0);
  await untilRead(w.app, 'nav_hud', /Route/, 3000, 'that the route is stopped');
  await untilNoRoute(w);
  const after = (await w.app.state()).nav.target_id;
  t.known('the HUD stops leading to the stopped route', !after || !after.startsWith('bgi:'), after);
  popup = await openTools(w);
  const [saved] = await untilPage(popup, `(() => {
    const o = [...document.querySelector('#select-saved-route').options].filter((x) => x.value).map((x) => [x.value, x.textContent]);
    return o.length ? o[0] : null;
  })()`, 5000, 'the saved route in the popup');
  await pick(popup, '#select-saved-route', saved);
  await untilPage(popup, `/Mora Line.*1\\/2.*2\\/3/.test(document.querySelector('#route-status-text').textContent)`, 4000, 'the popup showing the kept progress');
  await closePopup(w);
  await untilBar(w, 'Mora Line S1/2 2/3');
  t.check('continuing from the popup keeps the progress', true);

  // Finish both sections.
  since = w.app.mark();
  await walk(w.app, 233, 268, 2);
  await untilBar(w, 'S2/2 0/2');
  t.known('the last spot of a section beeps like the others', beeps(w.app, since).length === 1, beeps(w.app, since));
  await walk(w.app, 269, 364, 2);
  t.check('the HUD says the route is finished', await untilRead(w.app, 'nav_hud', /S2[^]*\(2\/2\)/, 4000, 'the finished section'));
  await untilBar(w, 'S2/2 2/2');
  t.check('farm spots are never marked on HoYoLAB', w.account.calls.length === 0, w.account.calls);

  popup = await openTools(w);
  await click(popup, '#btn-route-clear');
  await popupSays(popup, /Đã dừng/);
  await untilNoRoute(w);
}

/** The file button opens the system's file dialog; the test then hands the file over itself. */
async function openFileDialog(tab, button) {
  await tab.send('Page.setInterceptFileChooserDialog', { enabled: true });
  let opened = false;
  const off = tab.on((method) => { if (method === 'Page.fileChooserOpened') opened = true; });
  await click(tab, button);
  await untilPage(tab, 'true', 1, 'the page');
  for (const end = Date.now() + 2000; !opened && Date.now() < end;) await tab.eval('new Promise(requestAnimationFrame)');
  off();
  await tab.send('Page.setInterceptFileChooserDialog', { enabled: false });
  if (!opened) throw new Error(`${button} opens no file dialog`);
}
