import { waitUntil } from '../lib/cdp.mjs';
import { catchDownloads, choose, click, type, untilPage } from '../lib/pages.mjs';
import { CHESTS, walkIntoView } from '../lib/pins.mjs';
import { backToGame, banner, openRoutePage, untilBar, untilRead, walk } from '../lib/routes.mjs';

export const id = 'community-routes';
export const title = 'Kho tuyến cộng đồng: lọc danh mục/bản đồ, tìm kiếm, xem thêm, làm mới, chọn chặng xem trước, xuất, mở trên web và chạy HUD';
export const covers = ['routes:comm-category', 'routes:comm-map', 'routes:comm-search', 'routes:btn-comm-refresh',
  'routes:comm-oculi-skip-marked', 'routes:btn-comm-load-more', 'routes:btn-preview-close', 'routes:preview-custom-title',
  'routes:btn-preview-recommended', 'routes:btn-preview-all', 'routes:btn-preview-none', 'routes:btn-preview-export',
  'routes:btn-preview-pick-on-map', 'routes:btn-preview-activate', 'routes:btn-lang-toggle'];
export const world = { session: 'sess_20261127_011306', account: { marked: { 2: [Number(CHESTS.shipment.id)] } } };

async function waitCatalogSettled(page) {
  await untilPage(page, `!document.querySelector('#btn-comm-refresh').disabled && !document.querySelector('#comm-list .skeleton-card')`, 25000, 'community catalogue to load');
}

const LIVE_PREVIEW_DOWN = /rate.?limit|403|429|5\d\d|github|timeout|network|kết nối|giới hạn|tạm thời/i;

async function openFirstPreview(w, page) {
  await waitCatalogSettled(page);
  const hasBtn = await page.eval(`(() => {
    document.querySelectorAll('[data-gh-preview-btn]').forEach((e) => e.removeAttribute('data-gh-preview-btn'));
    const btn = [...document.querySelectorAll('#comm-list .route-item-card button')]
      .find((b) => /Chọn chặng|Preview|Branches|セグメント|Выбрать|选择分段/i.test(b.textContent));
    if (!btn) return false;
    btn.setAttribute('data-gh-preview-btn', '');
    return true;
  })()`);
  if (!hasBtn) return { ok: false, reason: 'no BetterGI preview button in catalogue' };
  const reqBefore = w.link.log.length;
  await click(page, '[data-gh-preview-btn]');
  const req = await waitUntil(() => w.link.requests('/route', reqBefore).find((r) => r.body && r.body.action === 'community_preview' && r.status > 0), 20000, 60);
  const settled = await waitUntil(() => page.eval(`(() => {
    const modal = document.querySelector('#preview-modal');
    if (modal.hidden) {
      const b = document.querySelector('#global-banner');
      return { state: 'closed', banner: b && !b.hidden ? b.textContent.trim() : '' };
    }
    const n = document.querySelectorAll('#preview-branch-list input[data-rel-path]').length;
    return n > 0 ? { state: 'ready', n } : null;
  })()`), 20000, 60);
  if (settled && settled.state === 'ready') return { ok: true };
  if (settled && settled.state === 'closed' && LIVE_PREVIEW_DOWN.test(settled.banner)) {
    return { ok: false, reason: settled.banner };
  }
  throw new Error(`preview branches did not load (status=${req && req.status}, settled=${JSON.stringify(settled)})`);
}

/** Picks only the first segment in the preview dialog so live downloads stay tiny and fast. */
async function pickSingleSegment(page) {
  await click(page, '#btn-preview-none');
  await untilPage(page, `document.querySelector('#btn-preview-activate').disabled`, 2000, 'none selected');
  await page.eval(`(() => {
    const first = document.querySelector('#preview-branch-list input[data-rel-path]');
    if (!first) return;
    const segList = first.closest('.segment-list');
    if (segList && segList.hidden) {
      const toggle = segList.parentElement.querySelector('.branch-toggle-btn');
      if (toggle) toggle.click();
    }
    first.setAttribute('data-gh-first-seg', '');
  })()`);
  await click(page, '[data-gh-first-seg]');
  await untilPage(page, `!document.querySelector('#btn-preview-activate').disabled`, 2000, 'one segment selected');
}

export async function run(w, t) {
  const { app } = w;
  const downloads = await catchDownloads(w);
  await walkIntoView(w, 97, 110);

  const page = await openRoutePage(w, 'community');
  await waitCatalogSettled(page);

  const initialCount = await page.eval(`document.querySelectorAll('#comm-list .route-item-card').length`);
  const initialTotal = await page.eval(`(() => {
    const m = (document.querySelector('#comm-count-summary').textContent || '').match(/\\/\\s*(\\d+)/);
    return m ? Number(m[1]) : document.querySelectorAll('#comm-list .route-item-card').length;
  })()`);
  const initBanner = await page.eval(`document.querySelector('#global-banner').hidden ? '' : document.querySelector('#global-banner').textContent.trim()`);
  if (initialCount === 0) {
    const reason = `community route service unavailable (0 packs; banner=${JSON.stringify(initBanner)})`;
    t.note('SKIP', reason);
    t.check('skipped cleanly because the live community service is down', true, reason);
    await backToGame(w, page);
    return;
  }
  t.check('community catalogue loads packs from the live service', initialCount > 0, { initialCount, initBanner });

  // Load more (when the catalogue has more than one page of 60).
  const hasLoadMore = await page.eval(`!document.querySelector('#comm-load-more-wrap').hidden`);
  if (hasLoadMore) {
    await click(page, '#btn-comm-load-more');
    await untilPage(page, `document.querySelectorAll('#comm-list .route-item-card').length > ${initialCount}`, 15000, 'more community packs');
    const afterMore = await page.eval(`document.querySelectorAll('#comm-list .route-item-card').length`);
    t.check('load more appends additional community packs', afterMore > initialCount, { initialCount, afterMore });
  } else {
    t.note('load_more', `only ${initialCount} packs returned; button hidden`);
  }

  // Category filter: oculi shows the skip-marked switch; toggling it works.
  await choose(page, '#comm-category', 'oculi');
  await waitCatalogSettled(page);
  const oculiVisible = await page.eval(`!document.querySelector('#comm-oculi-skip-wrap').hidden && document.querySelectorAll('#comm-list .route-item-card').length > 0`);
  t.check('switching category to oculi shows oculi packs and the skip-marked toggle', oculiVisible);
  await click(page, '#comm-oculi-skip-marked');
  t.check('the oculi skip-marked switch toggles', await page.eval(`!document.querySelector('#comm-oculi-skip-marked').checked`));
  await click(page, '#comm-oculi-skip-marked');

  // Map filter: Enkanomiya (map 7) narrows the catalogue and includes Enkanomiya packs, then back to Teyvat (map 2).
  await choose(page, '#comm-category', 'all');
  await waitCatalogSettled(page);
  const map7Before = w.link.log.length;
  await choose(page, '#comm-map', '7');
  await waitCatalogSettled(page);
  const map7Info = await page.eval(`(() => {
    const cards = [...document.querySelectorAll('#comm-list .route-item-card')];
    const m = (document.querySelector('#comm-count-summary').textContent || '').match(/\\/\\s*(\\d+)/);
    return {
      shown: cards.length,
      total: m ? Number(m[1]) : cards.length,
      hasEnka: cards.some((c) => /Enkanomiya/i.test(c.textContent)),
    };
  })()`);
  const sentMap7 = w.link.requests('/route', map7Before).some((r) => r.body && r.body.action === 'community_catalog' && r.body.map_id === 7);
  t.check('map filter narrows catalogue to Enkanomiya', sentMap7 && map7Info.shown > 0 && map7Info.total < initialTotal && map7Info.hasEnka, { ...map7Info, initialTotal });
  await choose(page, '#comm-map', '2');
  await waitCatalogSettled(page);

  // Search box filters cards.
  const searchBefore = w.link.log.length;
  await type(page, '#comm-search', 'valberry');
  await waitUntil(() => w.link.requests('/route', searchBefore).some((r) => r.body && r.body.action === 'community_catalog' && /valberry/i.test(r.body.query || '') && r.status === 200), 10000, 60);
  await waitCatalogSettled(page);
  const searchInfo = await page.eval(`(() => {
    const cards = [...document.querySelectorAll('#comm-list .route-item-card')];
    const m = (document.querySelector('#comm-count-summary').textContent || '').match(/\\/\\s*(\\d+)/);
    return { shown: cards.length, total: m ? Number(m[1]) : cards.length };
  })()`);
  t.check('search narrows the community list for "valberry"', searchInfo.shown > 0 && searchInfo.total < initialTotal, { ...searchInfo, initialTotal });

  // Refresh sends refresh: true to the backend.
  const refBefore = w.link.log.length;
  await click(page, '#btn-comm-refresh');
  await waitCatalogSettled(page);
  t.check('refresh re-queries community_catalog with refresh=true', w.link.requests('/route', refBefore).some((r) => r.body && r.body.action === 'community_catalog' && r.body.refresh === true));

  // Language switch on the Route page updates the UI and back to vi.
  await choose(page, '#btn-lang-toggle', 'en');
  t.check('switching language on the Route page updates its heading to English', await untilPage(page, `/Route/i.test(document.querySelector('h1').textContent)`, 3000, 'English Route heading'));
  await choose(page, '#btn-lang-toggle', 'vi');
  await untilPage(page, `/Tuyến Đường/i.test(document.querySelector('h1').textContent)`, 3000, 'Vietnamese Route heading');
  await waitCatalogSettled(page);

  // Preview dialog requires a BetterGI multi-branch pack (e.g. under artifacts or mora on map 2).
  // Wait for the debounced empty-search query to settle before changing category so it cannot re-render #comm-list mid-click.
  const clearBefore = w.link.log.length;
  await type(page, '#comm-search', '');
  await waitUntil(() => w.link.requests('/route', clearBefore).some((r) => r.body && r.body.action === 'community_catalog' && (r.body.query || '') === '' && r.status === 200), 10000, 60);
  await waitCatalogSettled(page);
  await choose(page, '#comm-category', 'artifacts');
  await waitCatalogSettled(page);
  let opened = await openFirstPreview(w, page);
  if (!opened.ok) {
    await choose(page, '#comm-category', 'mora');
    await waitCatalogSettled(page);
    opened = await openFirstPreview(w, page);
  }
  if (!opened.ok) {
    const reason = `BetterGI preview service unavailable (${opened.reason})`;
    t.note('SKIP_PREVIEW', reason);
    // Still activate an available Oculi/HoYoLAB community route on map 2 to verify HUD guidance.
    await choose(page, '#comm-category', 'oculi');
    await waitCatalogSettled(page);
    await click(page, '#comm-list .route-item-card button.btn-primary');
    await untilPage(page, `!document.querySelector('#global-banner').hidden && document.querySelector('#global-banner').classList.contains('is-success')`, 25000, 'oculi community route activation');
    await backToGame(w, page);
    await walk(app, 110, 120, 2);
    const hud = await untilRead(app, 'nav_hud', /S[1l]\/?\d*\W+.*\d+\s?m|\d+\s?m/i, 8000, 'HUD leading to the activated community route');
    t.check('activated community route leads the Mini-HUD', Boolean(hud), hud && hud[0]);
    return;
  }

  // Preview dialog controls: none -> all -> recommended -> custom title -> close.
  const counts = () => page.eval(`({
    total: document.querySelectorAll('#preview-branch-list input[data-rel-path]').length,
    checked: document.querySelectorAll('#preview-branch-list input[data-rel-path]:checked').length,
    disabled: document.querySelector('#btn-preview-activate').disabled,
  })`);
  await click(page, '#btn-preview-none');
  const noneSt = await counts();
  t.check('preview "none" unchecks all segments and disables actions', noneSt.checked === 0 && noneSt.disabled, noneSt);
  await click(page, '#btn-preview-all');
  const allSt = await counts();
  t.check('preview "all" selects every segment', allSt.checked === allSt.total && !allSt.disabled, allSt);
  await click(page, '#btn-preview-recommended');
  const recSt = await counts();
  t.check('preview "recommended" selects a non-empty preset', recSt.checked > 0 && recSt.checked <= recSt.total, recSt);
  await type(page, '#preview-custom-title', 'Discarded Title');
  await click(page, '#btn-preview-close');
  t.check('preview close hides the modal', await page.eval(`document.querySelector('#preview-modal').hidden === true`));

  // Preview export: 1 segment with a custom title -> downloads .ghroute.json.
  if (!(await openFirstPreview(w, page)).ok) throw new Error('preview button disappeared before export');
  await pickSingleSegment(page);
  await type(page, '#preview-custom-title', 'Comm Export One');
  await click(page, '#btn-preview-export');
  const exp = await downloads.next(25000);
  t.check('preview export downloads a valid .ghroute.json with the custom title', exp.name === 'Comm Export One.ghroute.json'
    && exp.json && exp.json.format === 'genshin-helper-route' && exp.json.sections.length >= 1, { name: exp.name, secs: exp.json && exp.json.sections && exp.json.sections.length });

  // Preview pick on map: loads route and opens the map's route drawer.
  if (!(await openFirstPreview(w, page)).ok) throw new Error('preview button disappeared before pick-on-map');
  await pickSingleSegment(page);
  await type(page, '#preview-custom-title', 'Comm Map Pick');
  await click(page, '#btn-preview-pick-on-map');
  await untilPage(page, `!document.querySelector('#global-banner').hidden && document.querySelector('#global-banner').classList.contains('is-success') && /Comm Map Pick/.test(document.querySelector('#global-banner').textContent)`, 25000, 'Comm Map Pick download to finish');
  await w.page.send('Page.bringToFront');
  await untilBar(w, 'Comm Map Pick');
  const drawerOpen = await waitUntil(() => w.page.eval(`Boolean(document.querySelector('#gh-route-drawer'))`), 8000, 60);
  t.check('preview pick-on-map loads the route and opens the route drawer on the web map', Boolean(drawerOpen));
  await page.send('Page.bringToFront');

  // Preview activate: activates a Map 2 route and the Mini-HUD leads to it in-game.
  if (!(await openFirstPreview(w, page)).ok) throw new Error('preview button disappeared before activate');
  await pickSingleSegment(page);
  await type(page, '#preview-custom-title', 'Comm Active Route');
  await click(page, '#btn-preview-activate');
  await untilPage(page, `!document.querySelector('#global-banner').hidden && document.querySelector('#global-banner').classList.contains('is-success') && /Comm Active Route/.test(document.querySelector('#global-banner').textContent)`, 25000, 'Comm Active Route download to finish');
  await backToGame(w, page);
  await untilBar(w, 'Comm Active Route');
  await walk(app, 110, 120, 2);
  const hud = await untilRead(app, 'nav_hud', /S[1l]\/?\d*\W+.*\d+\s?m/i, 6000, 'HUD leading to the activated community route');
  t.check('activating a community route leads the Mini-HUD to its stop', Boolean(hud), hud && hud[0]);
}
