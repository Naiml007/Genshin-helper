import { existsSync, readdirSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { waitUntil } from '../lib/cdp.mjs';
import { catchDownloads, click, untilPage } from '../lib/pages.mjs';
import { CHESTS } from '../lib/pins.mjs';
import { openTools, popupSays } from '../lib/routes.mjs';
import { closePopup, pick, popupIsOpen } from './popup_opens.mjs';

export const id = 'export-pins';
export const title = 'Xuất nhanh ghim đã đánh dấu từ popup theo đủ 4 định dạng JSON/GM_007';
export const covers = ['popup:select-export-format', 'popup:btn-export-pins', 'extcmd:GH_CMD_EXPORT_PINS',
  'route:POST /cross_map_export', 'callback:on_cross_map_export'];
const PIN_IDS = [Number(CHESTS.shipment.id), Number(CHESTS.containers.id)];
export const world = { session: 'sess_20261127_011306', account: { marked: { 2: PIN_IDS } } };

function listUserDownloads() {
  const dir = join(homedir(), 'Downloads');
  return existsSync(dir) ? new Set(readdirSync(dir)) : new Set();
}

async function runExport(w, downloads, logs, hijacks, fmt) {
  const popup = await openTools(w);
  await pick(popup, '#select-export-format', fmt);
  const reqBefore = w.link.log.length;
  const dlBefore = downloads.count();
  const logBefore = logs.length;
  const hjBefore = hijacks.length;
  await click(popup, '#btn-export-pins');
  await popupSays(popup, new RegExp(fmt, 'i'), 5000);
  const req = await waitUntil(
    () => w.link.requests('/cross_map_export', reqBefore).find((r) => r.status > 0),
    30000,
    80,
  );
  if (!req) throw new Error(`/cross_map_export did not finish for ${fmt} (logs=${JSON.stringify(logs.slice(logBefore))})`);
  const doneLog = await waitUntil(
    () => logs.slice(logBefore).find((l) => /xuất|export|failed|lỗi|error|affine|matched|đã xuất/i.test(l) && !/đang|fetching/i.test(l)),
    25000,
    60,
  );
  // _triggerClientFileDownload runs right before setLog(done), so a working download begins immediately.
  const started = await waitUntil(() => downloads.count() > dlBefore, 1000, 50);
  const file = started ? await downloads.next(8000) : null;
  if (await popupIsOpen(w)) {
    await closePopup(w).catch(async (e) => {
      void e;
      if (await popupIsOpen(w)) await closePopup(w);
    });
  }
  return { req, file, hijacked: hijacks.slice(hjBefore), doneLog: doneLog || logs.slice(logBefore).join(' | ') };
}

export async function run(w, t) {
  const downloads = await catchDownloads(w);
  const userDlBefore = listUserDownloads();
  const logs = [];
  const hijacks = [];
  const { targetInfos } = await w.chrome.browser.send('Target.getTargets');
  const mapTargetId = (targetInfos.find((x) => x.type === 'page' && x.url.includes('act.hoyolab.com')) || {}).targetId;
  await w.chrome.browser.send('Target.setDiscoverTargets', { discover: true });
  // HoYoLAB intercepts bubbling clicks on <a> inside document.body and calls window.open(blob, '_blank'),
  // which leaves a paused child target in headless CDP; close only that stray child tab so the journey
  // can continue checking all four formats while still reporting the missing download via t.known.
  const offTarget = w.chrome.browser.on((method, p) => {
    if (method === 'Target.targetCreated' && p.targetInfo.type === 'page' && mapTargetId && p.targetInfo.openerId === mapTargetId) {
      w.chrome.browser.send('Target.attachToTarget', { targetId: p.targetInfo.targetId, flatten: true })
        .then(async ({ sessionId }) => {
          await w.chrome.browser.session(sessionId).send('Runtime.runIfWaitingForDebugger').catch((e) => void e);
          await w.chrome.browser.send('Target.closeTarget', { targetId: p.targetInfo.targetId }).catch((e) => void e);
        })
        .catch((e) => void e);
    }
  });
  w.page.on((method, p) => {
    if (method === 'Page.windowOpen' && p.url) hijacks.push(p.url);
    if (method === 'Runtime.consoleAPICalled') {
      const txt = (p.args || []).map((a) => a.value ?? a.description ?? '').join(' ');
      if (txt.includes('Genshin Helper') || p.type === 'error') logs.push(txt);
    }
    if (method === 'Runtime.exceptionThrown') {
      logs.push(`EXC: ${(p.exceptionDetails && p.exceptionDetails.exception && p.exceptionDetails.exception.description) || ''}`);
    }
  });

  try {
    let popup = await openTools(w);
    const formats = await popup.eval(`[...document.querySelector('#select-export-format').options].map((o) => o.value)`);
    t.check('the popup offers all four export formats', formats.join() === 'kongying,appsample,genshinmap,canonical', formats);
    await closePopup(w);

    // 1. Canonical backup JSON.
    const canon = await runExport(w, downloads, logs, hijacks, 'canonical');
    t.note('canonical', canon.doneLog);
    t.check('canonical export matches both marked pins on the backend', canon.req.status === 200 && /\[canonical\]:\s*2\s+(khớp|matched)/i.test(canon.doneLog), canon.doneLog);
    const canonIds = (canon.file && canon.file.json && Array.isArray(canon.file.json.pins))
      ? canon.file.json.pins.map((p) => Number(p.hoyolab_id)).sort((a, b) => a - b)
      : [];
    // Product fault: page_main.js _triggerClientFileDownload appends <a> to document.body without stopPropagation;
    // HoYoLAB's global click handler calls preventDefault() + window.open(blob, '_blank'), cancelling the download.
    t.known(
      'canonical export downloads valid JSON containing the exact marked pins',
      Boolean(canon.file && canon.file.name.endsWith('.json')
        && canon.file.json && canon.file.json.schema === 'genshin-helper.canonical-pins.v1'
        && canon.file.json.map_id === 2
        && JSON.stringify(canonIds) === JSON.stringify([...PIN_IDS].sort((a, b) => a - b))),
      { name: canon.file && canon.file.name, ids: canonIds, hijacked: canon.hijacked, log: canon.doneLog },
    );

    // 2. Appsample JSON.
    const as = await runExport(w, downloads, logs, hijacks, 'appsample');
    t.note('appsample', as.doneLog);
    t.check('appsample export matches both marked pins on the backend', as.req.status === 200 && /\[appsample\]:\s*2\s+(khớp|matched)/i.test(as.doneLog), as.doneLog);
    const asIds = (as.file && as.file.json && Array.isArray(as.file.json.pins))
      ? as.file.json.pins.map((p) => Number(p.hoyolab_id)).sort((a, b) => a - b)
      : [];
    const asCoordsOk = Boolean(as.file && as.file.json && Array.isArray(as.file.json.pins)
      && as.file.json.pins.every((p) => Number.isFinite(p.lat) && Number.isFinite(p.lng) && p.type === 'o17'));
    t.known(
      'appsample export downloads valid JSON with converted coordinates for every marked pin',
      Boolean(as.file && as.file.name.endsWith('.json')
        && as.file.json && as.file.json.schema === 'genshin-helper.appsample-coords.v1'
        && JSON.stringify(asIds) === JSON.stringify([...PIN_IDS].sort((a, b) => a - b))
        && asCoordsOk),
      { name: as.file && as.file.name, hijacked: as.hijacked, log: as.doneLog },
    );

    // 3. Kongying Tavern JSON.
    const ky = await runExport(w, downloads, logs, hijacks, 'kongying');
    t.note('kongying', ky.doneLog);
    t.check('kongying export completes /cross_map_export with HTTP 200', ky.req.status === 200 && /\[kongying\]/i.test(ky.doneLog), ky.doneLog);
    const kyIds = ky.file && ky.file.json && Array.isArray(ky.file.json.Data_KYJG) ? ky.file.json.Data_KYJG : null;
    t.known('kongying export downloads a Data_KYJG JSON file', Boolean(ky.file && ky.file.name.endsWith('.json') && Array.isArray(kyIds)), { name: ky.file && ky.file.name, hijacked: ky.hijacked, log: ky.doneLog });
    t.known('kongying quick export includes the player marked pins (not 0 matched / empty Data_KYJG)', Boolean(kyIds && kyIds.length === PIN_IDS.length), { name: ky.file && ky.file.name, Data_KYJG: kyIds, log: ky.doneLog });

    // 4. genshinmap.github.io (GM_007~).
    const gm = await runExport(w, downloads, logs, hijacks, 'genshinmap');
    t.note('genshinmap', gm.doneLog);
    t.check('genshinmap export hits /cross_map_export and reports an error rather than hanging', gm.req.status === 200 && /genshinmap|affine|GM_007|đã xuất/i.test(gm.doneLog), gm.doneLog);
    t.known('genshinmap quick export downloads a GM_007~ file', Boolean(gm.file && gm.file.text.startsWith('GM_007~')), { file: gm.file && gm.file.name, status: gm.req.status, log: gm.doneLog });

    // Selected format persists across reopening the popup, and nothing landed in the user's real Downloads.
    popup = await openTools(w);
    t.check('the chosen export format is remembered when reopening the popup', await untilPage(popup, `document.querySelector('#select-export-format').value === 'genshinmap'`, 3000, 'saved export format'));
    await closePopup(w);
    const leaked = [...listUserDownloads()].filter((f) => !userDlBefore.has(f));
    t.check('nothing landed in the user Downloads folder', leaked.length === 0, leaked);
  } finally {
    offTarget();
  }
}
