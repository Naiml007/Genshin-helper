import { EXT_ID, waitUntil } from '../lib/cdp.mjs';
import { installFakeMiyoushe } from '../lib/fake_hoyolab.mjs';
import { click, untilPage } from '../lib/pages.mjs';
import { photographPopup } from '../lib/popup.mjs';
import { openTools } from '../lib/routes.mjs';
import { closePopup, popupIsOpen } from './popup_opens.mjs';

export const id = 'import-from-tabs';
export const title = 'Trình nhập đọc tiến độ trực tiếp từ tab HoYoLAB, Miyoushe (tài khoản giả) và AppSample (khách) đang mở mà không dùng file, cùng nút Mở nguồn / Mở HoYoLAB và Đảo chiều';
export const covers = [
  'importer:btn-read-hoyolab', 'importer:btn-read-appsample',
  'importer:btn-open-source', 'importer:btn-open-hoyolab',
  'importer:btn-swap-direction', 'importer:btn-start-sync',
  'importer:src-tab-miyoushe', 'importer:tgt-tab-miyoushe',
  'route:POST /cross_map_import_preview', 'route:POST /cross_map_import_history',
];

// 8 real Map 2 common chests pre-marked on the fake HoYoLAB account (zero files involved).
const HOYO_MARKED = [106870, 106902, 96051, 96050, 96049, 96048, 96047, 96046];
// Subset pre-marked on the offline fake Miyoushe account so HoYoLAB -> Miyoushe syncs the remaining pins.
const MIYOUSHE_MARKED = [106870, 106902];
// Enkanomiya chests 22852 and 22745 correspond to AppSample 25579 and 25496.
const ENKANOMIYA = [22852, 22745];
export const world = { session: 'sess_20261127_011306', account: { marked: { 2: HOYO_MARKED, 7: ENKANOMIYA } } };

// The link log keeps only the first 20 KB of the catalog. The progress IDs precede it.
function hasProgress(req, source, ids) {
  if (!req) return false;
  const body = typeof req.body === 'string' ? req.body : JSON.stringify(req.body);
  const key = source === 'appsample' ? 'found_ids' : '2';
  const match = body.match(new RegExp('"' + key + '":(\\[[0-9,]+\\])'));
  return body.includes('"source":"' + source + '"') && match
    && JSON.parse(match[1]).sort().join() === [...ids].sort().join();
}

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
  await untilPage(page, `document.readyState === 'complete' && document.querySelector('#dot-engine.is-ok') && document.querySelector('#dot-hoyolab.is-ok')`, 15000, 'Importer ready');
  return page;
}

export async function run(w, t) {
  const page = await openImporterPage(w);
  let asTab = null;
  let miyousheTab = null;
  try {
    // 1. "Open HoYoLAB" button (#btn-open-hoyolab): focuses the existing HoYoLAB tab (no duplicate tab).
    const tabsBeforeHoyo = (await w.chrome.browser.send('Target.getTargets')).targetInfos.filter((x) => x.type === 'page' && /act\.hoyolab\.com/i.test(x.url)).length;
    await click(page, '#btn-open-hoyolab');
    const hoyoFocused = await waitUntil(() => w.page.eval(`document.visibilityState === 'visible'`), 5000, 60);
    const tabsAfterHoyo = (await w.chrome.browser.send('Target.getTargets')).targetInfos.filter((x) => x.type === 'page' && /act\.hoyolab\.com/i.test(x.url)).length;
    t.check('#btn-open-hoyolab brings the open HoYoLAB tab forward without duplicating it',
      Boolean(hoyoFocused) && tabsAfterHoyo === tabsBeforeHoyo, { tabsBeforeHoyo, tabsAfterHoyo });

    // 2. "Open source" button (#btn-open-source) with active source = AppSample: opens a guest AppSample tab.
    await page.send('Page.bringToFront');
    await click(page, '#btn-open-source');
    const asTarget = await waitUntil(
      async () => (await w.chrome.browser.send('Target.getTargets')).targetInfos.find((x) => x.type === 'page' && /appsample\.com/i.test(x.url)),
      10000,
      80,
    );
    t.check('#btn-open-source opens an AppSample map tab', Boolean(asTarget), asTarget && asTarget.url);
    if (!asTarget) return;

    const { sessionId } = await w.chrome.browser.send('Target.attachToTarget', { targetId: asTarget.targetId, flatten: true });
    asTab = w.chrome.browser.session(sessionId);
    await asTab.send('Page.enable');
    await asTab.send('Runtime.enable');
    await asTab.send('Page.bringToFront');

    const asReady = await waitUntil(() => asTab.eval(`(() => {
      const b = window.__GH_BRIDGE__;
      const ctx = b && b.getContext && b.getContext();
      const st = ctx && ctx.store && ctx.store.getState && ctx.store.getState();
      return Boolean(st && st.markersComplete && Array.isArray(st.markers) && st.markers.length > 500);
    })()`), 30000, 200);
    if (!asReady) throw new Error('AppSample guest catalog did not load');

    // Seed 12 real Map 2 common chests into guest AppSample's localStorage ('gim-local-markers'), zero files.
    const seededIds = await asTab.eval(`(() => {
      const st = window.__GH_BRIDGE__.getContext().store.getState();
      const ids = st.markers
        .filter((m) => m && Number(m.mapId) === 2 && m.type === 'o17' && Number.isFinite(Number(m.id)))
        .slice(0, 12)
        .map((m) => Number(m.id));
      localStorage.setItem('gim-local-markers', JSON.stringify({ found: ids }));
      return ids;
    })()`);
    t.check('seeded 12 guest AppSample common chest IDs in localStorage', seededIds.length === 12, seededIds.length);

    // 3. Read directly from the open guest AppSample tab (#btn-read-appsample) -> preview against HoYoLAB.
    await page.send('Page.bringToFront');
    const prevAsBefore = w.link.log.length;
    await click(page, '#btn-read-appsample');
    await untilPage(page, `!document.querySelector('#preview-body').hidden && Number(document.querySelector('#kpi-source').textContent.trim()) === 12`, 25000, 'AppSample tab read preview');
    const asReq = w.link.requests('/cross_map_import_preview', prevAsBefore).find((r) => r.status === 200);
    const asKpi = await page.eval(`({
      src: Number(document.querySelector('#kpi-source').textContent.trim()),
      sel: Number(document.querySelector('#kpi-selected').textContent.trim()),
      already: Number(document.querySelector('#kpi-already').textContent.trim()),
      banner: document.querySelector('#source-banner').textContent.trim(),
    })`);
    t.check('#btn-read-appsample reads progress from the open guest AppSample tab and matches pins to HoYoLAB',
      hasProgress(asReq, 'appsample', seededIds) && asKpi.src === 12 && (asKpi.sel + asKpi.already) >= 8, asKpi);
    await photographPopup(page, t.dir, 'from_appsample_tab');

    // 4. Swap direction (#btn-swap-direction) -> HoYoLAB source -> AppSample target, and verify #src-tab-hoyolab.
    await click(page, '#btn-swap-direction');
    const swappedOk = await untilPage(page, `!document.querySelector('#panel-hoyolab').hidden && document.querySelector('#src-tab-hoyolab').classList.contains('is-active') && document.querySelector('#tgt-tab-appsample').classList.contains('is-active')`, 3000, 'swapped direction to HoYoLAB -> AppSample');
    t.check('#btn-swap-direction flips source to HoYoLAB and target to AppSample', Boolean(swappedOk));
    await untilPage(page, "document.querySelector('#dot-engine.is-ok') && document.querySelector('#dot-source.is-ok')", 8000, 'source ready after swap');

    // 5. Read directly from the open fake-account HoYoLAB tab (#btn-read-hoyolab) -> preview against AppSample.
    // Keep the real Teyvat catalog and progress UI, with cloud writes confined to the guest tab.
    await asTab.eval(`(() => {
      const { progress } = window.__GH_BRIDGE__.getContext();
      window.__testMarks = new Set();
      const cloud = {
        auth: { currentUser: { uid: 'virtual-player' } },
        loadFound: async () => new Set(window.__testMarks),
        replaceFound: async (_, ids) => { window.__testMarks = new Set(ids); }
      };
      progress.deps.ensureCloud = async () => cloud;
    })()`);
    const expected = HOYO_MARKED.length + ENKANOMIYA.length;
    const prevHoyoBefore = w.link.log.length;
    await click(page, '#btn-read-hoyolab');
    await untilPage(page, `!document.querySelector('#preview-body').hidden && Number(document.querySelector('#kpi-source').textContent.trim()) === ${expected}`, 25000, 'HoYoLAB tab read preview');
    const hoyoReq = w.link.requests('/cross_map_import_preview', prevHoyoBefore).find((r) => r.status === 200);
    const hoyoKpi = await page.eval(`({
      src: Number(document.querySelector('#kpi-source').textContent.trim()),
      sel: Number(document.querySelector('#kpi-selected').textContent.trim()),
      already: Number(document.querySelector('#kpi-already').textContent.trim()),
      banner: document.querySelector('#source-banner').textContent.trim(),
    })`);
    t.check('#btn-read-hoyolab reads Teyvat and Enkanomiya pins and matches them to AppSample',
      hasProgress(hoyoReq, 'hoyolab', HOYO_MARKED) && hoyoKpi.src === expected && (hoyoKpi.sel + hoyoKpi.already) >= 8, hoyoKpi);
    await photographPopup(page, t.dir, 'from_hoyolab_tab');

    // A mark made between preview and sync must survive Undo.
    await asTab.eval(`window.__testMarks.add('25496'); true`);
    await untilPage(page, `!document.querySelector('#btn-start-sync').disabled`, 5000, 'AppSample signed in');
    await click(page, '#btn-start-sync');
    await click(page, '#btn-start-sync');
    await untilPage(page, `document.querySelector('#sync-banner.is-success') && document.querySelector('#history-list .history-row button')`, 10000, 'AppSample sync');
    const written = await asTab.eval(`[...window.__testMarks]`);
    t.check('Teyvat tab writes Enkanomiya pins and keeps existing marks',
      written.includes('25579') && written.includes('25496') && written.length === hoyoKpi.sel, written);
    await click(page, '#history-list .history-row button');
    await click(page, '#history-list .history-row button');
    await untilPage(page, `document.querySelector('#history-list .badge-reverted')`, 10000, 'AppSample undo');
    const kept = await asTab.eval(`[...window.__testMarks]`);
    t.check('AppSample Undo preserves the pin added after preview', kept.length === 1 && kept[0] === '25496', kept);

    // 6. Offline fake-account Miyoushe tab: exercise #src-tab-miyoushe (Miyoushe -> HoYoLAB read & preview).
    miyousheTab = await w.chrome.newPage();
    const miyoushe = await installFakeMiyoushe(miyousheTab, { marked: { 2: MIYOUSHE_MARKED } });
    await miyousheTab.send('Page.navigate', { url: 'https://act.mihoyo.com/ys/app/interactive-map/index.html#/map/2' });
    await untilPage(miyousheTab, `document.readyState === 'complete' && document.cookie.includes('ltuid_v2=')`, 10000, 'offline Miyoushe tab ready');

    await page.send('Page.bringToFront');
    await click(page, '#tgt-tab-hoyolab');
    await click(page, '#src-tab-miyoushe');
    const miyousheSrcReady = await untilPage(
      page,
      `document.querySelector('#src-tab-miyoushe').classList.contains('is-active') && document.querySelector('#tgt-tab-hoyolab').classList.contains('is-active') && document.querySelector('#dot-source.is-ok') && document.querySelector('#dot-hoyolab.is-ok')`,
      10000,
      'Miyoushe -> HoYoLAB ready',
    );
    t.check('#src-tab-miyoushe selects Miyoushe source and detects the offline Miyoushe tab', Boolean(miyousheSrcReady));

    const miyousheReadBefore = miyoushe.requests.length;
    await click(page, '#btn-read-hoyolab');
    await untilPage(
      page,
      `!document.querySelector('#preview-body').hidden && Number(document.querySelector('#kpi-source').textContent.trim()) === ${MIYOUSHE_MARKED.length}`,
      25000,
      'Miyoushe source preview',
    );
    const miyousheReadReqs = miyoushe.requests.slice(miyousheReadBefore).filter((r) => r.endpoint === 'mark_map_point_list');
    t.check('#src-tab-miyoushe reads marked pins from api-takumi.mihoyo.com with lang=zh-cn',
      miyousheReadReqs.length > 0
        && miyousheReadReqs.every((r) => r.host === 'api-takumi.mihoyo.com' && r.lang === 'zh-cn'),
      miyousheReadReqs.slice(0, 3));

    // 7. Exercise #tgt-tab-miyoushe (HoYoLAB -> Miyoushe preview, batch write, and 1-click Undo).
    await click(page, '#tgt-tab-miyoushe');
    const miyousheTgtReady = await untilPage(
      page,
      `document.querySelector('#src-tab-hoyolab').classList.contains('is-active') && document.querySelector('#tgt-tab-miyoushe').classList.contains('is-active') && document.querySelector('#dot-source.is-ok') && document.querySelector('#dot-hoyolab.is-ok')`,
      10000,
      'HoYoLAB -> Miyoushe ready',
    );
    t.check('#tgt-tab-miyoushe selects Miyoushe target with HoYoLAB source', Boolean(miyousheTgtReady));

    await click(page, '#btn-read-hoyolab');
    await untilPage(
      page,
      `!document.querySelector('#preview-body').hidden && Number(document.querySelector('#kpi-source').textContent.trim()) === ${expected} && !document.querySelector('#btn-start-sync').disabled`,
      25000,
      'HoYoLAB -> Miyoushe preview ready',
    );
    const miyousheBatchBefore = miyoushe.requests.length;
    await click(page, '#btn-start-sync');
    await click(page, '#btn-start-sync');
    await untilPage(page, `document.querySelector('#sync-banner.is-success') && document.querySelector('#history-list .history-row button')`, 10000, 'Miyoushe sync');
    const miyousheWriteReqs = miyoushe.requests.slice(miyousheBatchBefore).filter((r) => r.endpoint === 'batch_mark_map_point');
    const miyousheMap2After = miyoushe.markedIds(2).sort((a, b) => a - b);
    const miyousheMap7After = miyoushe.markedIds(7).sort((a, b) => a - b);
    t.check('#tgt-tab-miyoushe writes pins via api-takumi.mihoyo.com with lang=zh-cn',
      miyousheWriteReqs.length > 0
        && miyousheWriteReqs.every((r) => r.host === 'api-takumi.mihoyo.com' && r.lang === 'zh-cn' && r.bodyLang === 'zh-cn')
        && HOYO_MARKED.every((id) => miyousheMap2After.includes(id))
        && ENKANOMIYA.every((id) => miyousheMap7After.includes(id)),
      { writeReqs: miyousheWriteReqs, map2: miyousheMap2After, map7: miyousheMap7After });

    await click(page, '#history-list .history-row button');
    await click(page, '#history-list .history-row button');
    await untilPage(page, `document.querySelector('#history-list .history-row:first-child .badge-reverted')`, 10000, 'Miyoushe undo');
    t.check('Miyoushe Undo reverts synced pins while keeping pre-existing marks',
      miyoushe.markedIds(2).sort((a, b) => a - b).join() === [...MIYOUSHE_MARKED].sort((a, b) => a - b).join()
        && miyoushe.markedIds(7).length === 0,
      { map2: miyoushe.markedIds(2), map7: miyoushe.markedIds(7) });
  } finally {
    if (miyousheTab) await miyousheTab.send('Page.close').catch((err) => void err);
    if (asTab) await asTab.send('Page.close').catch((err) => void err);
    await page.send('Page.close').catch((err) => void err);
  }
}
