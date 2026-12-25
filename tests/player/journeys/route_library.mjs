import { readdirSync, readFileSync } from 'node:fs';
import { waitUntil } from '../lib/cdp.mjs';
import { catchDownloads, choose, click, pickFiles, type, untilPage } from '../lib/pages.mjs';
import { backToGame, banner, fixture, openRoutePage, openTools, popupSays, untilBar, untilLeadsTo, untilNoRoute, walk } from '../lib/routes.mjs';
import { closePopup } from './popup_opens.mjs';

export const id = 'route-library';
export const title = 'Thư viện tuyến: nhập và gộp file, tìm, bật, xuất, đặt lại, dừng, xóa; file xuất ra giống hệt file đã nhập';
export const covers = ['routes:import-files', 'routes:import-title', 'routes:import-map-filter', 'routes:import-save-chk',
  'routes:import-activate-chk', 'routes:btn-import-merge', 'routes:btn-import-export', 'routes:btn-import-clear-files',
  'routes:lib-search', 'routes:btn-lib-open-folder', 'routes:btn-lib-refresh', 'routes:btn-export-active-top', 'routes:btn-reset-active-top',
  'routes:btn-clear-active-top', 'popup:btn-route-export', 'popup:btn-route-reset', 'popup:btn-open-route-hub',
  'route:POST /route', 'callback:on_route_command'];
export const world = { session: 'sess_20261127_012040' };

const card = (name) => `[...document.querySelectorAll('#lib-list .route-item-card')].find((c) => c.querySelector('.route-item-title').textContent === ${JSON.stringify(name)})`;
const cards = (page) => page.eval(`[...document.querySelectorAll('#lib-list .route-item-title')].map((e) => e.textContent)`);
const untilCards = (page, names) => untilPage(page, `JSON.stringify([...document.querySelectorAll('#lib-list .route-item-title')].map((e) => e.textContent)) === ${JSON.stringify(JSON.stringify(names))}`, 4000, `the library showing ${names.join(', ') || 'nothing'}`);
const untilCardSays = (page, name, text) => untilPage(page, `(() => { const c = ${card(name)}; return Boolean(c && c.textContent.includes(${JSON.stringify(text)})); })()`, 4000, `"${text}" on the card of ${name}`);

/** Waits for a `POST /route { action: 'list_saved' }` request sent after `since` to finish. */
async function waitListSaved(w, since, timeoutMs = 5000) {
  const hit = await waitUntil(() => w.link.requests('/route', since).find((r) => r.method === 'POST' && r.status > 0
    && (r.body && (typeof r.body === 'object' ? r.body.action === 'list_saved' : String(r.body).includes('"action":"list_saved"')))), timeoutMs, 40);
  if (!hit) throw new Error(`list_saved did not finish within ${timeoutMs} ms`);
}

/** Refreshes the saved library and waits for the app response before reading or clicking cards. */
async function refreshLibrary(w, page) {
  const since = w.link.log.length;
  await click(page, '#btn-lib-refresh');
  await waitListSaved(w, since);
}

/** Presses a button on the card of one route, waiting until a library refresh stops replacing it. */
async function onCard(page, name, button, timeoutMs = 5000) {
  await untilPage(page, `(() => {
    const c = ${card(name)};
    if (!c) return false;
    const b = [...c.querySelectorAll('button')].find((x) => x.textContent === ${JSON.stringify(button)});
    if (!b || b.disabled) return false;
    document.querySelectorAll('[data-gh-test]').forEach((e) => e.removeAttribute('data-gh-test'));
    b.setAttribute('data-gh-test', '');
    return true;
  })()`, timeoutMs, `button "${button}" on the card of ${name}`);
  await click(page, '[data-gh-test]');
}

/** What matters of a route file to the player: names, places and order of its stops. */
const essence = (doc) => ({ title: doc.title, map: doc.map_id, sections: doc.sections.map((s) => [s.name, s.stops.map((x) => [x.id, x.kind, x.name, x.note || '', x.lat, x.lng])]) });
const same = (a, b) => JSON.stringify(essence(a)) === JSON.stringify(essence(b));

export async function run(w, t) {
  const { app } = w;
  const inGame = async (act) => { await app.desktop({ focus: 'game' }); await act(); await app.desktop({ focus: 'browser' }); };
  const downloads = await catchDownloads(w);
  await walk(app, 230, 268);
  await w.untilWeb((s) => s.player && s, 15000, 'the player arrow');
  const popup = await openTools(w);
  await click(popup, '#btn-open-route-hub');
  // The popup's button opens the Route page; the test then drives its own copy of that page.
  t.check('the popup opens the Route page', await untilHub(w));
  const page = await openRoutePage(w, 'import');

  // Keep a file for later without running it.
  await click(page, '#import-activate-chk');
  await pickFiles(page, '#import-files', [fixture('lakeside.ghroute.json')]);
  await untilPage(page, `document.querySelector('#import-title').value`, 3000, 'a name for the picked file');
  const name = await page.eval(`document.querySelector('#import-title').value`);
  t.check('the page offers the name the route has in its file', name === 'Lake Loop', name);
  await type(page, '#import-title', 'Lake Loop');
  await click(page, '#btn-import-merge');
  await banner(page, /Đã nạp/);
  await untilNoRoute(w);
  // Merge two files into one download: nothing is kept, nothing runs.
  await click(page, '#btn-import-clear-files');
  await pickFiles(page, '#import-files', [fixture('lakeside.ghroute.json'), fixture('mora_line.json')]);
  await untilPage(page, `document.querySelectorAll('#import-chip-row .file-chip').length === 2`, 3000, 'both picked files');
  await type(page, '#import-title', 'Two In One');
  await click(page, '#btn-import-export');
  const merged = await downloads.next();
  t.check('merging gives one file with all sections in the order picked', merged.name === 'Two In One.ghroute.json'
    && merged.json.sections.map((s) => s.name).join() === 'Lake Shore,Hill Top,Mora Line #1,Mora Line #2', { name: merged.name, sections: merged.json && merged.json.sections.map((s) => s.name) });
  // A map filter that fits none of the files says so.
  await choose(page, '#import-map-filter', '7');
  await click(page, '#btn-import-merge');
  await banner(page, /Không có chặng tuyến nào khớp/);
  await choose(page, '#import-map-filter', '');
  // Remove one file, run the other.
  await click(page, '#import-chip-row .file-chip-rm');
  await untilPage(page, `document.querySelectorAll('#import-chip-row .file-chip').length === 1`, 2000, 'one file left');
  await click(page, '#import-activate-chk');
  await type(page, '#import-title', 'Mora Line');
  await click(page, '#btn-import-merge');
  await banner(page, /Đã nạp.*Mora Line/);
  await untilBar(w, 'Mora Line S1/2');

  // The library: the running route first; search ignores accents and case.
  const libSince = w.link.log.length;
  await click(page, '.hub-tab[data-tab="library"]');
  await waitListSaved(w, libSince);
  await untilCards(page, ['Mora Line', 'Lake Loop']);
  await untilCardSays(page, 'Mora Line', 'Đang chạy');
  await type(page, '#lib-search', 'LÀKE');
  await untilCards(page, ['Lake Loop']);
  await type(page, '#lib-search', 'zzz');
  await untilCards(page, []);
  t.check('an empty search result says so', await page.eval(`!!document.querySelector('#lib-list .empty-title')`));
  await type(page, '#lib-search', '');
  await untilCards(page, ['Mora Line', 'Lake Loop']);

  const since = app.mark();
  await click(page, '#btn-lib-open-folder');
  const { target } = await app.waitEvent((e) => e.ev === 'opened', 3000, 'the folder of the routes', since);
  t.check('the folder button opens the folder that holds the files', readdirSync(target).filter((f) => f.endsWith('.ghroute.json')).length === 2, target);

  // Switch routes from the library.
  await onCard(page, 'Lake Loop', 'Kích hoạt');
  await banner(page, /Đã kích hoạt tuyến: Lake Loop/);
  await untilCards(page, ['Lake Loop', 'Mora Line']);
  await inGame(async () => { await walk(app, 250, 268, 2); await untilLeadsTo(app, 'Amber Chest'); });
  t.check('switching routes in the library leads the HUD along the other one', true);

  // Exported from the card, from the page header and from the popup: always the imported route.
  const original = JSON.parse(readFileSync(fixture('lakeside.ghroute.json'), 'utf8'));
  let file;
  for (const [where, press] of [
    ['its card', () => onCard(page, 'Lake Loop', 'Xuất file')],
    ['the page header', () => click(page, '#btn-export-active-top')],
    ['the popup', async () => { await click(await openTools(w), '#btn-route-export'); }],
  ]) {
    await press();
    file = await downloads.next();
    t.check(`the file exported from ${where} is the route that was imported`, /^lake-loop-.*\.ghroute\.json$/.test(file.name) && same(file.json, original), { name: file.name, got: file.json && essence(file.json) });
  }
  const colours = (doc) => doc.sections.map((s) => s.color).join();
  t.check('a single imported route keeps the colours of its sections', colours(file.json) === colours(original), colours(file.json));
  await closePopup(w);

  // Progress shows on the card and goes back to zero on the second click only.
  for (const [where, reset] of [
    ['its card', async () => { await onCard(page, 'Lake Loop', 'Đặt lại 0%'); await untilCardSays(page, 'Lake Loop', 'Bấm lại để về 0%'); await untilCardSays(page, 'Lake Loop', '1/4 (25%)'); await onCard(page, 'Lake Loop', 'Bấm lại để về 0%'); }],
    ['the page header', async () => { await click(page, '#btn-reset-active-top'); await untilCardSays(page, 'Lake Loop', '1/4 (25%)'); await click(page, '#btn-reset-active-top'); }],
    ['the popup', async () => { const p = await openTools(w); await click(p, '#btn-route-reset'); await click(p, '#btn-route-reset', { text: 'Xác nhận' }); await popupSays(p, /0%/); await closePopup(w); }],
  ]) {
    await inGame(async () => { await walk(app, 250, 268, 2); await untilLeadsTo(app, 'Amber Chest'); await app.press('alt+f'); });
    await untilBar(w, 'S1/2 1/3');
    await refreshLibrary(w, page);
    await untilCardSays(page, 'Lake Loop', '1/4 (25%)');
    await reset();
    await untilBar(w, 'S1/2 0/3');
    await refreshLibrary(w, page);
    await untilCardSays(page, 'Lake Loop', '0/4 (0%)');
    t.check(`the route can be put back to 0% from ${where}`, true);
  }

  // Stop, then delete.
  const clearSince = w.link.log.length;
  await click(page, '#btn-clear-active-top');
  await banner(page, /Đã dừng/);
  await untilNoRoute(w);
  await waitListSaved(w, clearSince);
  await untilPage(page, `!document.querySelector('#lib-list .route-item-card.is-active')`, 4000, 'active card cleared after stop');
  await onCard(page, 'Lake Loop', 'Xóa');
  await untilCardSays(page, 'Lake Loop', 'Bấm lại để xóa');
  t.check('one click does not delete', (await cards(page)).includes('Lake Loop'));
  await onCard(page, 'Lake Loop', 'Bấm lại để xóa');
  await untilCards(page, ['Mora Line']);
  const kept = readdirSync(target);
  t.check('the file of the deleted route is gone, the other stays', kept.length === 1 && kept[0].startsWith('mora-line'), kept);
  await backToGame(w, page);
}

async function untilHub(w) {
  for (const end = Date.now() + 5000; Date.now() < end;) {
    const { targetInfos } = await w.chrome.browser.send('Target.getTargets');
    if (targetInfos.some((x) => x.url.endsWith('/routes.html'))) return true;
  }
  return false;
}
