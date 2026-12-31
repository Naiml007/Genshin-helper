import { waitUntil } from '../lib/cdp.mjs';
import { catchDownloads, choose, click, type, untilPage } from '../lib/pages.mjs';
import { showPins } from '../lib/pins.mjs';
import { backToGame, banner, openRoutePage, openTools, popupSays, untilBar, walk } from '../lib/routes.mjs';
import { closePopup } from './popup_opens.mjs';

export const id = 'route-builder';
export const title = 'Tạo tuyến từ ghim trên bản đồ, xuất .ghpins.json, bật tắt tự qua/bắt ghim và mở link tuyến HoYoLAB';
export const covers = ['popup:input-route-url', 'popup:btn-route-open-url', 'routes:import-share-url', 'routes:btn-import-open-url',
  'extcmd:GH_CMD_OPEN_ROUTE_URL', 'routes:builder-provider', 'routes:builder-mode', 'routes:btn-read-pins',
  'routes:builder-title', 'routes:builder-max-stops', 'routes:builder-opt-tsp', 'routes:builder-cluster-tp',
  'routes:builder-save-chk', 'routes:btn-build-activate', 'routes:btn-build-export', 'routes:chk-route-auto-pass',
  'routes:chk-route-auto-detour', 'routes:pins-provider', 'routes:btn-pins-scan', 'routes:btn-pins-export'];
export const world = { session: 'sess_20261127_012040' };

const FAKE_CUSTOM_PINS_JS = `(() => {
  if (window.__ghFakeCustomPinsInstalled) return;
  window.__ghFakeCustomPinsInstalled = true;
  const origFetch = window.fetch.bind(window);
  const ok = (data) => Promise.resolve(new Response(JSON.stringify({ retcode: 0, message: 'OK', data }), {
    status: 200, headers: { 'Content-Type': 'application/json' },
  }));
  const SPOTS = [
    { id: 9001, name: 'Lake Ore One', y_pos: 3592.6, x_pos: -10549.0, content: 'By the stone', spot_icon: 'https://upload-os-bbs.hoyolab.com/upload/2024/01/01/test1.png' },
    { id: 9002, name: 'Lake Ore Two', y_pos: 3653.8, x_pos: -10509.2, content: 'Behind rock', spot_icon: 'https://upload-os-bbs.hoyolab.com/upload/2024/01/01/test2.png' },
    { id: 9003, name: 'Lake Ore Three', y_pos: 3686.3, x_pos: -10509.1, content: 'Hillside ledge', spot_icon: 'https://upload-os-bbs.hoyolab.com/upload/2024/01/01/test3.png' },
  ];
  window.fetch = function (input, init) {
    const raw = typeof input === 'string' ? input : (input && input.url) || '';
    if (raw.includes('/v1/map/spot_kind/get_spot_kinds')) {
      const u = new URL(raw);
      const mid = Number(u.searchParams.get('map_id') || 2);
      if (mid !== 2) return ok({ list: [], is_sync: false, already_share: false });
      return ok({
        list: [
          { id: 901, name: 'Farm Notes', is_game: 1, icon_url: '' },
          { id: 902, name: 'In-Game Pins', is_game: 2, icon_url: '' },
        ],
        is_sync: false, already_share: false,
      });
    }
    if (raw.includes('/v1/map/spot/get_map_spots_by_kinds')) {
      const body = init && init.body ? JSON.parse(init.body) : {};
      if (Number(body.map_id) !== 2) return ok({ spots: {} });
      const spots = {};
      for (const k of (body.kind_ids || [])) {
        if (Number(k) === 901) {
          spots[k] = { list: SPOTS.map(({ id, name, y_pos, x_pos }) => ({ id, name, y_pos, x_pos })) };
        } else if (Number(k) === 902) {
          spots[k] = { list: [{ id: 9099, name: 'Game Pin', y_pos: 3600, x_pos: -10520 }] };
        }
      }
      return ok({ spots });
    }
    if (raw.includes('/v1/map/spot/get_map_spot_detail')) {
      const u = new URL(raw);
      const id = Number(u.searchParams.get('id'));
      const hit = SPOTS.find((s) => s.id === id) || { id, name: 'Game Pin', content: '', spot_icon: '' };
      return ok({ info: { id: hit.id, name: hit.name, content: hit.content, spot_icon: hit.spot_icon } });
    }
    return origFetch(input, init);
  };
})()`;

export async function run(w, t) {
  const { app } = w;
  const downloads = await catchDownloads(w);
  await walk(app, 120, 148);
  await w.untilWeb((s) => s.player && s, 15000, 'the player arrow');
  await w.page.eval(FAKE_CUSTOM_PINS_JS);
  await showPins(w, 'Rương Thường');

  const page = await openRoutePage(w, 'builder');

  // 1. Switches: chk-route-auto-pass & chk-route-auto-detour update both UI and saved config.json.
  const initPass = await page.eval(`document.querySelector('#chk-route-auto-pass').checked`);
  const initDetour = await page.eval(`document.querySelector('#chk-route-auto-detour').checked`);
  await click(page, '#chk-route-auto-pass');
  await waitUntil(() => app.config().route_auto_pass === !initPass, 4000, 50);
  await click(page, '#chk-route-auto-detour');
  await waitUntil(() => app.config().route_auto_detour_nearby === !initDetour, 4000, 50);
  t.check(
    'auto-pass and auto-detour switches save into config.json',
    app.config().route_auto_pass === !initPass && app.config().route_auto_detour_nearby === !initDetour,
    { initPass, initDetour, cfgPass: app.config().route_auto_pass, cfgDetour: app.config().route_auto_detour_nearby },
  );
  // Flip auto-pass back on so farm routes behave normally.
  await click(page, '#chk-route-auto-pass');
  await waitUntil(() => app.config().route_auto_pass === initPass, 4000, 50);

  // 2. Raw custom pins export (.ghpins.json): scans groups, skips in-game group by default, fetches details.
  await choose(page, '#pins-provider', 'hoyolab');
  t.check('kongying is disabled for raw custom pin export', await page.eval(`document.querySelector('#pins-provider option[value="kongying"]').disabled === true`));
  await click(page, '#btn-pins-scan');
  await untilPage(page, `!document.querySelector('#pins-groups').hidden && !document.querySelector('#btn-pins-export').disabled`, 10000, 'scanned custom pin groups');
  const groupState = await page.eval(`[...document.querySelectorAll('#pins-groups .pin-group-row')].map((r) => ({
    text: r.textContent.trim(),
    checked: r.querySelector('input[type="checkbox"]').checked,
  }))`);
  t.check('scan selects custom group and leaves in-game group unchecked by default', groupState.length === 2 && groupState[0].checked && !groupState[1].checked, groupState);
  await click(page, '#btn-pins-export');
  const ghpins = await downloads.next(10000);
  t.check(
    'exported .ghpins.json has the 3 custom pins with fetched notes and excludes in-game pins',
    /^custom-pins_hoyolab_\d{4}-\d{2}-\d{2}\.ghpins\.json$/.test(ghpins.name)
      && ghpins.json && ghpins.json.format === 'genshin-helper-custom-pins'
      && ghpins.json.pins.length === 3
      && ghpins.json.pins.some((p) => p.name === 'Lake Ore Two' && p.note === 'Behind rock'),
    { name: ghpins.name, count: ghpins.json && ghpins.json.pins && ghpins.json.pins.length },
  );

  // 3. Builder from pins on the web map: visible mode reads live HoYoLAB pins, custom mode builds + exports + activates.
  await choose(page, '#builder-provider', 'hoyolab');
  await choose(page, '#builder-mode', 'visible');
  await click(page, '#btn-read-pins');
  await untilPage(page, `!document.querySelector('#btn-build-activate').disabled && document.querySelectorAll('#builder-pin-preview .pin-preview-row').length > 0`, 10000, 'visible map pins read');
  const visCountText = await page.eval(`document.querySelector('#builder-pin-summary').textContent`);
  t.check('builder reads visible HoYoLAB pins from the open map tab', /\d+/.test(visCountText), visCountText);

  await choose(page, '#builder-mode', 'custom');
  await click(page, '#btn-read-pins');
  await untilPage(page, `document.querySelector('#builder-pin-preview').textContent.includes('Lake Ore One')`, 10000, 'custom pins read into builder');
  await type(page, '#builder-title', 'Lake Custom TSP');
  await type(page, '#builder-max-stops', '10');
  // Exercise opt-tsp, cluster-tp, save-chk toggles (off then back on so all 3 are driven).
  for (const sel of ['#builder-opt-tsp', '#builder-cluster-tp', '#builder-save-chk']) {
    await click(page, sel);
    await click(page, sel);
  }
  await click(page, '#btn-build-export');
  const built = await downloads.next(10000);
  const builtStops = built.json && built.json.sections ? built.json.sections.flatMap((s) => s.stops.filter((x) => x.kind === 'collectible')) : [];
  t.check(
    'builder exports a .ghroute.json containing the built stops',
    built.name === 'Lake Custom TSP.ghroute.json' && built.json && built.json.format === 'genshin-helper-route'
      && builtStops.length === 4 && builtStops.some((s) => s.name === 'Lake Ore One'),
    { name: built.name, stopCount: builtStops.length },
  );

  await click(page, '#btn-build-activate');
  await banner(page, /Đã nạp.*Lake Custom TSP/, 8000);
  await w.page.send('Page.bringToFront');
  await untilBar(w, 'Lake Custom TSP');
  t.check('builder activates the route on the web map', true);
  await page.send('Page.bringToFront');

  // 4. Route URL boxes: Route page (#import-share-url + #btn-import-open-url) and Popup (#input-route-url + #btn-route-open-url).
  const shareUrl = await page.eval(`new Promise((res) => {
    chrome.runtime.sendMessage({
      kind: 'API_REQUEST', path: '/route', method: 'POST',
      body: { action: 'community_catalog', category: 'hoyolab', map_id: 2, query: '', lang: 'vi', offset: 0, limit: 15, refresh: false },
    }, (r) => {
      const packs = (r && r.ok && r.data && r.data.packs) || [];
      const hit = packs.find((p) => typeof p.share_url === 'string' && p.share_url.includes('share_id='));
      res(hit ? hit.share_url : '');
    });
  })`);

  await click(page, '.hub-tab[data-tab="import"]');
  await type(page, '#import-share-url', 'https://example.com/not-hoyolab');
  await click(page, '#btn-import-open-url');
  t.check('Route page rejects an invalid route URL', Boolean(await banner(page, /HoYoLAB(?:\s*\/\s*Miyoushe)? Interactive Map|hợp lệ|valid/i, 4000)));

  if (!shareUrl) {
    t.note('SKIP_SHARE_URL', 'HoYoLAB recommend catalogue returned no share_url (service down)');
    await backToGame(w, page);
    return;
  }
  const shareId = (shareUrl.match(/share_id=([^&#]+)/) || [])[1];
  const urlWithLang = shareUrl.includes('?') ? `${shareUrl}&lang=en-us` : `${shareUrl}?lang=en-us`;
  await type(page, '#import-share-url', urlWithLang);
  await click(page, '#btn-import-open-url');
  await banner(page, /Đang mở link tuyến/, 4000);
  await backToGame(w, page);
  const navFromPage = await waitUntil(async () => {
    const href = await w.page.eval('location.href');
    return href.includes(`share_id=${shareId}`) && !/lang=en-us/i.test(href) ? href : null;
  }, 15000, 100);
  t.check('Route page URL box navigates the HoYoLAB tab to the share_id and strips lang', Boolean(navFromPage), navFromPage);

  // Move the map tab away from the share_id so the popup URL box proves a fresh navigation.
  await w.page.send('Page.navigate', { url: 'https://act.hoyolab.com/ys/app/interactive-map/index.html?lang=vi-vn#/map/2' });
  await waitUntil(async () => !(await w.page.eval('location.href')).includes(`share_id=${shareId}`), 10000, 100);
  await w.mapReady();

  const popup = await openTools(w);
  await click(popup, '#btn-route-import');
  await untilPage(popup, '!document.querySelector("#route-import-tray").hidden', 3000, 'route import tray open');
  await type(popup, '#input-route-url', 'https://example.com/bad');
  await click(popup, '#btn-route-open-url');
  t.check('popup URL box rejects an invalid route URL', Boolean(await popupSays(popup, /HoYoLAB(?:\s*\/\s*Miyoushe)? Interactive Map|hợp lệ|valid/i, 4000)));

  await type(popup, '#input-route-url', urlWithLang);
  await click(popup, '#btn-route-open-url');
  await popupSays(popup, /Đang mở link tuyến/, 4000);
  await closePopup(w);
  const navFromPopup = await waitUntil(async () => {
    const href = await w.page.eval('location.href');
    return href.includes(`share_id=${shareId}`) && !/lang=en-us/i.test(href) ? href : null;
  }, 15000, 100);
  t.check('popup URL box navigates the HoYoLAB tab to the share_id and strips lang', Boolean(navFromPopup), navFromPopup);
}
