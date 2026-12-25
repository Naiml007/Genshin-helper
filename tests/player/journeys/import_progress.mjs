import { EXT_ID, waitUntil } from '../lib/cdp.mjs';
import { choose, click, pickFiles, untilPage } from '../lib/pages.mjs';
import { fixture, openTools } from '../lib/routes.mjs';
import { closePopup, popupIsOpen } from './popup_opens.mjs';

export const id = 'import-progress';
export const title = 'Nhập tiến độ từ file Appsample, Travel Guide và Kongying sang tài khoản HoYoLAB: chọn mức tin cậy, đồng bộ lô <=100, hủy giữa chừng và hoàn tác 1-Click';
export const covers = [
  'popup:btn-open-importer', 'importer:btn-lang-toggle', 'importer:btn-recheck',
  'importer:src-tab-appsample', 'importer:src-tab-kongying', 'importer:tgt-tab-hoyolab', 'importer:tgt-tab-appsample',
  'importer:btn-jump-travel-guide', 'importer:btn-copy-tg-path',
  'importer:input-appsample-file', 'importer:input-travel-guide-files', 'importer:input-kongying-file',
  'importer:chk-tier-exact', 'importer:chk-tier-medium', 'importer:chk-tier-ambig',
  'importer:btn-start-sync', 'importer:btn-cancel-sync', 'importer:btn-reload-map',
  'route:POST /cross_map_import_preview', 'route:POST /cross_map_import_history',
];

// 105 real Map 2 Mainland common chests matching tests/player/fixtures/appsample_sample.json.
const EXPECTED_HOYO_IDS = [
  96051, 96050, 96049, 96048, 96047, 96046, 96044, 96043, 96042, 96041,
  96040, 96039, 96038, 92361, 84727, 68359, 68358, 67279, 64822, 64821,
  64820, 64818, 64817, 64816, 64815, 64814, 64813, 64812, 64811, 64807,
  64806, 64805, 64804, 64803, 64801, 64798, 64796, 64795, 64794, 64791,
  64790, 64789, 64788, 64787, 64786, 64784, 64783, 64782, 64781, 64780,
  64779, 64778, 64777, 64776, 64775, 55880, 55879, 55878, 55877, 55876,
  55875, 55874, 55873, 55872, 55871, 55870, 55869, 55868, 55867, 55866,
  55865, 52063, 50372, 50371, 50358, 50357, 50356, 50353, 50349, 50348,
  50345, 50338, 50257, 50211, 50177, 43493, 41766, 28801, 28799, 28798,
  28797, 26698, 24800, 23123, 23030, 18262, 15834, 15787, 12066, 11625,
  11511, 11510, 7601, 7590, 7589,
];
const PRE_MARKED = [96050, 96051];
const sorted = (arr) => [...arr].map(Number).sort((a, b) => a - b);

export const world = { session: 'sess_20261127_011306', account: { marked: { 2: PRE_MARKED } } };

async function openImporterPage(w) {
  const popup = await openTools(w);
  await click(popup, '#btn-open-importer');
  const url = `chrome-extension://${EXT_ID}/importer.html`;
  const target = await waitUntil(async () => (await w.chrome.browser.send('Target.getTargets')).targetInfos.find((x) => x.url === url), 5000, 30);
  if (!target) throw new Error('the Importer page did not open');
  await waitUntil(async () => !(await popupIsOpen(w)), 1500, 30);
  if (await popupIsOpen(w)) {
    await closePopup(w).catch((e) => {
      if (!/No target with given id/i.test(String(e && e.message))) throw e;
    });
  }
  const { sessionId } = await w.chrome.browser.send('Target.attachToTarget', { targetId: target.targetId, flatten: true });
  const page = w.chrome.browser.session(sessionId);
  await page.send('Page.enable');
  await page.send('Runtime.enable');
  await page.send('Page.bringToFront');
  await untilPage(page, `document.readyState === 'complete' && document.querySelector('#dot-engine.is-ok') && document.querySelector('#dot-hoyolab.is-ok')`, 15000, 'Importer readiness checks');
  return page;
}

export async function run(w, t) {
  const page = await openImporterPage(w);

  // Readiness check + recheck + language toggle.
  await click(page, '#btn-recheck');
  await untilPage(page, `document.querySelector('#dot-engine.is-ok') && document.querySelector('#dot-hoyolab.is-ok')`, 8000, 'recheck readiness');
  const readyText = await page.eval(`document.querySelector('#text-hoyolab').textContent.trim()`);
  t.check('Importer detects both desktop app and signed-in HoYoLAB target with 2 pre-marked pins', /2/.test(readyText), readyText);

  await choose(page, '#btn-lang-toggle', 'en');
  t.check('switching Importer language updates the heading to English', await untilPage(page, `/Progress/i.test(document.querySelector('h1').textContent)`, 3000, 'English Importer heading'));
  await choose(page, '#btn-lang-toggle', 'vi');
  await untilPage(page, `/Đồng Bộ/i.test(document.querySelector('h1').textContent)`, 3000, 'Vietnamese Importer heading');

  // 1. AppSample file (106 markers = 2 already marked + 103 exact new + 1 unmatched).
  await pickFiles(page, '#input-appsample-file', [fixture('appsample_sample.json')]);
  await untilPage(page, `!document.querySelector('#preview-body').hidden`, 25000, 'AppSample import preview');
  const kpi = await page.eval(`({
    src: document.querySelector('#kpi-source').textContent.trim(),
    already: document.querySelector('#kpi-already').textContent.trim(),
    selected: document.querySelector('#kpi-selected').textContent.trim(),
    unmatched: document.querySelector('#kpi-unmatched').textContent.trim(),
    exact: document.querySelector('#cnt-tier-exact').textContent.trim(),
  })`);
  t.check('AppSample preview counts source, pre-marked, matched and unmatched pins accurately',
    kpi.src === '106' && kpi.already === '2' && kpi.selected === '103' && kpi.unmatched === '1' && kpi.exact === '103', kpi);

  // Exercise matching tier checkboxes.
  await click(page, '#chk-tier-exact');
  const afterUncheck = await page.eval(`({ sel: document.querySelector('#kpi-selected').textContent.trim(), disabled: document.querySelector('#btn-start-sync').disabled })`);
  await click(page, '#chk-tier-medium');
  await click(page, '#chk-tier-medium');
  await click(page, '#chk-tier-ambig');
  await click(page, '#chk-tier-ambig');
  await click(page, '#chk-tier-exact');
  const afterRecheck = await page.eval(`({ sel: document.querySelector('#kpi-selected').textContent.trim(), disabled: document.querySelector('#btn-start-sync').disabled })`);
  t.check('toggling matching tiers updates selected count and disables start when zero',
    afterUncheck.sel === '0' && afterUncheck.disabled && afterRecheck.sel === '103' && !afterRecheck.disabled,
    { afterUncheck, afterRecheck });

  // 2. Cancel mid-sync: delay batch 1 slightly so cancel lands cleanly between batch 1 (80) and batch 2 (23).
  w.account.failNext('batch_mark_map_point', { delayMs: 650 });
  const callsBeforeCancel = w.account.calls.length;
  await click(page, '#btn-start-sync');
  await click(page, '#btn-start-sync');
  await untilPage(page, `!document.querySelector('#btn-cancel-sync').hidden`, 4000, 'Cancel button during sync');
  await click(page, '#btn-cancel-sync');
  await untilPage(page, `!document.querySelector('#sync-banner').hidden && document.querySelector('#sync-banner').classList.contains('is-warn')`, 10000, 'cancelled sync banner');
  const cancelCalls = w.account.calls.slice(callsBeforeCancel).filter((c) => c.endpoint === 'batch_mark_map_point');
  const afterCancelIds = sorted(w.account.markedIds(2));
  t.check('cancel stops after the in-flight batch of 80 without sending the second batch',
    cancelCalls.length === 1 && cancelCalls[0].ids.length === 80 && afterCancelIds.length === 82,
    { batches: cancelCalls.map((c) => c.ids.length), markedCount: afterCancelIds.length });

  // Undo the partial cancelled batch: removes only the 80 added pins and leaves PRE_MARKED intact.
  await untilPage(page, `document.querySelectorAll('#history-list .history-row button').length >= 1`, 6000, 'undo button for partial sync');
  await click(page, '#history-list .history-row button');
  await click(page, '#history-list .history-row button');
  await untilPage(page, `!document.querySelector('#sync-banner').hidden && document.querySelector('#sync-banner').classList.contains('is-success') && document.querySelectorAll('#history-list .badge-reverted').length >= 1`, 10000, 'partial undo completed');
  t.check('undoing the cancelled batch restores the exact pre-marked pins',
    JSON.stringify(sorted(w.account.markedIds(2))) === JSON.stringify(PRE_MARKED),
    { count: w.account.markedIds(2).length });

  // 3. Full sync (103 pins -> 2 batches of 80 and 23, both <= 100), reload button, then 1-Click Undo.
  await pickFiles(page, '#input-appsample-file', [fixture('appsample_sample.json')]);
  await untilPage(page, `!document.querySelector('#preview-body').hidden && document.querySelector('#kpi-selected').textContent.trim() === '103'`, 15000, 'fresh AppSample preview');
  const callsBeforeFull = w.account.calls.length;
  await click(page, '#btn-start-sync');
  await click(page, '#btn-start-sync');
  await untilPage(page, `!document.querySelector('#sync-banner').hidden && document.querySelector('#sync-banner').classList.contains('is-success') && !document.querySelector('#btn-reload-map').hidden`, 15000, 'full sync completed');
  const fullCalls = w.account.calls.slice(callsBeforeFull).filter((c) => c.endpoint === 'batch_mark_map_point');
  const batchSizes = fullCalls.map((c) => c.ids.length);
  const afterFullIds = sorted(w.account.markedIds(2));
  t.check('full sync writes all 103 new pins in batches of at most 100 and leaves the exact expected set on HoYoLAB',
    fullCalls.length === 2 && batchSizes.every((n) => n > 0 && n <= 100) && batchSizes[0] === 80 && batchSizes[1] === 23
      && fullCalls.every((c) => c.ok && c.is_delete === false)
      && JSON.stringify(afterFullIds) === JSON.stringify(sorted(EXPECTED_HOYO_IDS)),
    { batchSizes, markedCount: afterFullIds.length });

  // 1-Click Undo removes only the 103 added pins and keeps PRE_MARKED.
  await click(page, '#history-list .history-row button');
  await click(page, '#history-list .history-row button');
  await untilPage(page, `document.querySelectorAll('#history-list .badge-reverted').length >= 2 && !document.querySelector('#sync-banner').hidden && document.querySelector('#sync-banner').classList.contains('is-success') && !document.querySelector('#btn-reload-map').hidden`, 15000, 'full undo settled');
  t.check('1-click undo removes only the imported pins and preserves the 2 pre-marked pins',
    JSON.stringify(sorted(w.account.markedIds(2))) === JSON.stringify(PRE_MARKED),
    sorted(w.account.markedIds(2)));

  // Exercise Reload Target Map button (overlap HoYoLAB reload with Travel Guide checks and Appsample tab load).
  await w.page.eval(`window.__ghBeforeReload = true`);
  let reloaded = false;
  const offLoad = w.page.on((method) => { if (method === 'Page.frameStartedLoading' || method === 'Page.frameNavigated') reloaded = true; });
  await click(page, '#btn-reload-map');
  const cleared = await waitUntil(async () => reloaded || !(await w.page.eval(`Boolean(window.__ghBeforeReload)`)), 10000, 50);
  offLoad();
  const reloadReadyP = w.mapReady(20000).then(() => null, (e) => e);

  // 4. Travel Guide source file: jump + copy path + warns without Appsample tab + resolves with guest Appsample tab.
  await click(page, '#btn-jump-travel-guide');
  const tgOpen = await page.eval(`Boolean(document.querySelector('#panel-appsample details.tg-guide').open)`);
  await click(page, '#btn-copy-tg-path');
  t.check('Travel Guide quick jump opens the guide section', tgOpen);

  await pickFiles(page, '#input-travel-guide-files', [fixture('travel_guide_sample.json')]);
  await untilPage(page, `!document.querySelector('#source-banner').hidden && document.querySelector('#source-banner').classList.contains('is-warn')`, 5000, 'Travel Guide warning without Appsample tab');
  t.check('Travel Guide import warns cleanly when no Appsample tab is open', true);

  const asBefore = w.link.log.length;
  const asTab = await w.chrome.newPage();
  try {
    await asTab.send('Page.navigate', { url: 'https://genshin-impact-map.appsample.com/' });
    const [reloadErr, asReady] = await Promise.all([
      reloadReadyP,
      waitUntil(async () => {
        const bridgeOk = await asTab.eval(`(() => {
          const b = window.__GH_BRIDGE__;
          const ctx = b && b.getContext && b.getContext();
          const st = ctx && ctx.store && ctx.store.getState && ctx.store.getState();
          return Boolean(st && st.markersComplete);
        })()`);
        if (!bridgeOk) return false;
        return w.link.log.slice(asBefore).some((r) => r.body && (typeof r.body === 'object' ? r.body.provider_id === 'appsample' : String(r.body).includes('"provider_id":"appsample"')));
      }, 30000, 80),
    ]);
    if (reloadErr) throw reloadErr;
    t.check('reload target map button reloads the HoYoLAB map cleanly', Boolean(cleared));
    await page.send('Page.bringToFront');
    if (asReady) {
      await pickFiles(page, '#input-travel-guide-files', [fixture('travel_guide_sample.json')]);
      await untilPage(page, `!document.querySelector('#preview-body').hidden && Number(document.querySelector('#kpi-source').textContent.trim()) === 5`, 20000, 'Travel Guide preview');
      const tgKpi = await page.eval(`({ src: document.querySelector('#kpi-source').textContent.trim(), sel: document.querySelector('#kpi-selected').textContent.trim() })`);
      t.check('Travel Guide file resolves its 5 markers through a guest Appsample tab and matches HoYoLAB', tgKpi.src === '5' && Number(tgKpi.sel) >= 4, tgKpi);
    } else {
      t.note('SKIP_TG_LIVE', 'live Appsample catalog did not finish loading within 30 s');
    }
  } finally {
    await asTab.send('Page.close').catch((e) => void e);
  }

  // 5. Kongying Data_KYJG source file + direction tabs.
  await page.send('Page.bringToFront');
  await click(page, '#tgt-tab-appsample');
  await click(page, '#tgt-tab-hoyolab');
  await click(page, '#src-tab-kongying');
  t.check('switching source tab to Kongying opens the Kongying file dropzone', await page.eval(`!document.querySelector('#panel-kongying').hidden`));
  const kyBefore = w.link.log.length;
  await pickFiles(page, '#input-kongying-file', [fixture('kongying_sample.json')]);
  const kyReq = await waitUntil(() => w.link.requests('/cross_map_import_preview', kyBefore).find((r) => r.status > 0), 30000, 60);
  await untilPage(page, `document.querySelector('#preview-loading').hidden`, 10000, 'Kongying preview to finish');
  const kyState = await page.eval(`({
    ready: !document.querySelector('#preview-body').hidden,
    src: document.querySelector('#kpi-source').textContent.trim(),
    sel: document.querySelector('#kpi-selected').textContent.trim(),
    banner: document.querySelector('#source-banner').hidden ? '' : document.querySelector('#source-banner').textContent.trim(),
  })`);
  // Live Kongying API/CDN can be temporarily down (e.g. stale EdgeOne bundle -> 404/522); skip cleanly with reason if so.
  const kyDown = (!kyReq || kyReq.status >= 500 || !kyState.ready)
    && /Could not discover Kongying|HTTP (404|5\d\d)|request failed|OAuth/i.test(kyState.banner);
  if (kyDown) {
    t.note('SKIP_KONGYING', `live Kongying v3 API/CDN unavailable (${kyState.banner})`);
  } else {
    t.check('Kongying Data_KYJG file resolves and previews matching pins on HoYoLAB',
      Boolean(kyReq && kyReq.status === 200 && kyState.ready && Number(kyState.sel) > 0),
      { status: kyReq && kyReq.status, ...kyState });
  }
  await click(page, '#src-tab-appsample');
  await page.send('Page.close');
}
