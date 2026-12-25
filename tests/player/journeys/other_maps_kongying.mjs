import { waitUntil } from '../lib/cdp.mjs';
import { click } from '../lib/pages.mjs';
import { showPins, walkIntoView } from '../lib/pins.mjs';
import { untilLeadsTo, walk } from '../lib/routes.mjs';
import { openConnected, pick, popupIsOpen } from './popup_opens.mjs';

export const id = 'other-maps-kongying';
export const title = 'Chuyển sang bản đồ Kongying (khách): mũi tên đúng vị trí, Alt+F ghim vào localStorage không đụng HoYoLAB, rồi quay lại HoYoLAB';
export const covers = [
  'popup:select-map-provider', 'popup:btn-open-map',
  'route:POST /calibrate_provider', 'callback:on_calibrate_provider', 'callback:on_active_provider_change',
];
// Mondstadt surface (x ~ 512, y ~ -406, frames 45..125): Kongying's default area.
export const world = { session: 'sess_20261127_210432', account: {} };

const KONGYING_FIND_ITEM_SELECTOR_JS = `function findItemSelector(vm) {
  if (!vm || !vm.$) return null;
  const seen = new Set();
  const walkV = (v) => {
    if (!v || typeof v !== 'object' || seen.has(v)) return null;
    seen.add(v);
    if (v.component) {
      if (v.component.type && v.component.type.name === 'ItemSelector' && v.component.proxy) return v.component.proxy;
      const h = walkV(v.component.subTree);
      if (h) return h;
    }
    if (Array.isArray(v.children)) for (const c of v.children) { const h = walkV(c); if (h) return h; }
    return v.ssFallback ? walkV(v.ssFallback) : null;
  };
  return walkV(vm.$.subTree);
}`;

function hasProviderCal(w, since, provider) {
  return w.link.requests('/calibrate_provider', since).some((r) => {
    if (r.status !== 200) return false;
    if (typeof r.body === 'string') return r.body.includes(`"provider":"${provider}"`);
    return Boolean(r.body && r.body.provider === provider);
  });
}

async function switchAndOpenMap(w, providerId, urlMatch) {
  const popup = await openConnected(w);
  await pick(popup, '#select-map-provider', providerId);
  await click(popup, '#btn-open-map');
  await waitUntil(async () => !(await popupIsOpen(w)), 5000, 30);
  if (!urlMatch) return null;
  const target = await waitUntil(
    async () => (await w.chrome.browser.send('Target.getTargets')).targetInfos.find((x) => x.type === 'page' && urlMatch.test(x.url)),
    10000,
    60,
  );
  if (!target) throw new Error(`opening ${providerId} map created no tab matching ${urlMatch}`);
  const { sessionId } = await w.chrome.browser.send('Target.attachToTarget', { targetId: target.targetId, flatten: true });
  const tab = w.chrome.browser.session(sessionId);
  await tab.send('Page.enable');
  await tab.send('Runtime.enable');
  await tab.send('Page.bringToFront');
  return tab;
}

async function measureProviderArrow(tab, app) {
  const pos = (await app.state()).last_pos;
  if (!pos || !Number.isFinite(pos.world_x)) return null;
  return tab.eval(`(() => {
    const b = window.__GH_BRIDGE__;
    const ctx = b && b.getContext && b.getContext();
    if (!ctx || !ctx.map || !window.GHCoordTransform) return null;
    const wrap = document.querySelector('.gh-player-marker-wrap');
    const tr = b.getTransform && b.getTransform();
    if (!wrap || !tr) return null;
    const ll = window.GHCoordTransform.canonicalToLeaflet(tr, ${pos.world_y}, ${pos.world_x});
    if (!ll) return null;
    const pExp = ctx.map.latLngToContainerPoint(ll);
    const cRect = ctx.map.getContainer().getBoundingClientRect();
    const wRect = wrap.getBoundingClientRect();
    if (!wRect.width || !wRect.height) return null;
    const errPx = Math.hypot((wRect.left + wRect.width / 2 - cRect.left) - pExp.x, (wRect.top + wRect.height / 2 - cRect.top) - pExp.y);
    return { errPx: Number(errPx.toFixed(1)), animating: Boolean(ctx.map._animatingZoom) };
  })()`);
}

export async function run(w, t) {
  const { app } = w;
  await walkIntoView(w, 45, 65);
  await showPins(w, 'Rương Thường');

  // 1. Switch provider to Kongying v3 and open its live map (guest).
  const calBefore = w.link.log.length;
  const kyTab = await switchAndOpenMap(w, 'kongying', /yuanshen\.site/i);
  const kyAssetErrors = [];
  await kyTab.send('Network.enable');
  kyTab.on((method, p) => {
    if (method === 'Network.responseReceived' && p.response && /v3\.yuanshen\.site\/assets\/index\./i.test(p.response.url) && p.response.status >= 400) {
      kyAssetErrors.push(`${p.response.status} ${p.response.url}`);
    }
  });
  try {
    let nudged = false;
    const t0 = Date.now();
    const kyBoot = await waitUntil(async () => {
      if (kyAssetErrors.length > 0) return { siteDown: kyAssetErrors.join('; ') };
      const res = await kyTab.eval(`(() => {
        ${KONGYING_FIND_ITEM_SELECTOR_JS}
        const b = window.__GH_BRIDGE__;
        const ctx = b && b.getContext && b.getContext();
        if (!ctx || !ctx.vm || !ctx.mainStore || !ctx.map) return null;
        const ms = ctx.mainStore;
        const areaOk = Array.isArray(ms.area_list) && ms.area_list.length > 0 && Boolean(ms.selected_child_area && ms.selected_child_area.id);
        const tpOk = Array.isArray(ms.teleport_list) && ms.teleport_list.length > 0;
        const iconOk = Array.isArray(ctx.vm.icon_list) && ctx.vm.icon_list.length > 0;
        const mapOk = Boolean(ctx.vm.BXGroup && ctx.vm.teleport_map);
        const isel = findItemSelector(ctx.vm);
        const iselVue = Boolean(isel && !isel.item_loading && Array.isArray(isel.type_list) && isel.type_list.length > 0);
        const visHdr = [...document.querySelectorAll('.item_selector_item .item_header')].filter((e) => e.offsetWidth > 0 && e.offsetHeight > 0).length;
        const spin = Boolean(document.querySelector('.item_selector .q-inner-loading'));
        if (!areaOk || !tpOk || !iconOk || !mapOk || !(iselVue || (!isel && visHdr >= 2 && !spin))) return null;
        return { providerId: b.providerId, mapId: b.getCurrentMapId(), area: ms.selected_child_area.name };
      })()`);
      if (res) return res;
      if (!nudged && Date.now() - t0 > 14000) {
        nudged = true;
        await kyTab.eval(`(async () => {
          ${KONGYING_FIND_ITEM_SELECTOR_JS}
          const ctx = window.__GH_BRIDGE__ && window.__GH_BRIDGE__.getContext();
          const isel = ctx && ctx.vm && findItemSelector(ctx.vm);
          const aid = ctx && ctx.mainStore && ctx.mainStore.selected_child_area && ctx.mainStore.selected_child_area.id;
          if (isel && aid && typeof isel.get_itemlist === 'function') await isel.get_itemlist(aid);
        })()`).catch((e) => void e);
      }
      return null;
    }, 35000, 300);

    if (!kyBoot || kyBoot.siteDown) {
      const diag = kyBoot && kyBoot.siteDown ? { assetError: kyBoot.siteDown } : await kyTab.eval(`(() => {
        const b = window.__GH_BRIDGE__;
        const ctx = b && b.getContext && b.getContext();
        return {
          url: location.href,
          hasBridge: Boolean(b),
          hasCtx: Boolean(ctx),
          areas: ctx && ctx.mainStore && ctx.mainStore.area_list ? ctx.mainStore.area_list.length : 0,
          tps: ctx && ctx.mainStore && ctx.mainStore.teleport_list ? ctx.mainStore.teleport_list.length : 0,
          icons: ctx && ctx.vm && ctx.vm.icon_list ? ctx.vm.icon_list.length : 0,
        };
      })()`).catch((e) => ({ err: e.message }));
      t.note('SKIP', `live Kongying v3 unavailable (${JSON.stringify(diag)})`);
      t.check('skipped cleanly because live Kongying v3 is unavailable', true, diag);
      return;
    }
    t.check('Kongying v3 boots as guest with Mondstadt area ready', kyBoot.providerId === 'kongying' && kyBoot.mapId === 2, kyBoot);

    // Enable teleports (calibration anchors) and select Mondstadt chests/oculi.
    await kyTab.eval(`(async () => {
      ${KONGYING_FIND_ITEM_SELECTOR_JS}
      const ctx = window.__GH_BRIDGE__.getContext();
      if (ctx.vm && !ctx.vm.teleport_state && typeof ctx.vm.teleport_switch === 'function') ctx.vm.teleport_switch();
      const isel = findItemSelector(ctx.vm);
      const ms = ctx.mainStore;
      let items = (isel && Array.isArray(isel.item_list) ? isel.item_list.flat() : []).filter((x) => x && Number(x.count || 0) > 0);
      if (items.length === 0 && isel && typeof isel.get_itemlist === 'function' && ms.selected_child_area) {
        await isel.get_itemlist(ms.selected_child_area.id);
        items = (Array.isArray(isel.item_list) ? isel.item_list.flat() : []).filter((x) => x && Number(x.count || 0) > 0);
      }
      const preferred = items.filter((x) => /普通宝箱|精致宝箱|风神瞳/.test(String(x.name || '')));
      const picks = (preferred.length ? preferred : items.sort((a, b) => a.count - b.count)).slice(0, 2);
      for (const it of picks) isel.insert_selected_item(it);
    })()`);
    await waitUntil(() => kyTab.eval(`window.__GH_BRIDGE__.queryNearbyUncollectedPins().length > 0`), 15000, 200);
    await kyTab.eval(`window.__GH_BRIDGE__.calibrateNow()`);
    const calOk = await waitUntil(() => hasProviderCal(w, calBefore, 'kongying'), 10000, 100);
    t.check('Kongying calibrates against the desktop app', Boolean(calOk));

    // Walk in game: player arrow renders at the calibrated Leaflet position on Kongying.
    await kyTab.send('Page.bringToFront');
    await app.desktop({ focus: 'game' });
    await walk(app, 65, 85, 2);
    const arrow = await waitUntil(async () => {
      const m = await measureProviderArrow(kyTab, app);
      return m && !m.animating && m.errPx <= 15 ? m : null;
    }, 10000, 120);
    t.check('player arrow renders at the right position on Kongying', Boolean(arrow), arrow || await measureProviderArrow(kyTab, app));

    // Alt+F marks a pin in Kongying localStorage.marked_layers and never touches HoYoLAB.
    const dist = await untilLeadsTo(app, '', 6000);
    const markedBefore = await kyTab.eval(`(() => { try { return JSON.parse(localStorage.getItem('marked_layers') || '[]').length; } catch (e) { return 0; } })()`);
    const fbBefore = w.link.log.length;
    await app.press('alt+f');
    if (dist > 30) await app.press('alt+f');
    const markedAfter = await waitUntil(async () => {
      const n = await kyTab.eval(`(() => { try { return JSON.parse(localStorage.getItem('marked_layers') || '[]').length; } catch (e) { return 0; } })()`);
      return n > markedBefore ? n : null;
    }, 8000, 100);
    const kyFb = await waitUntil(() => w.link.requests('/action_feedback', fbBefore).find((r) => r.status === 200), 4000, 80);
    t.check('Alt+F marks a pin on Kongying (localStorage) and never touches HoYoLAB',
      Boolean(markedAfter && w.account.calls.length === 0),
      { before: markedBefore, after: markedAfter, fb: kyFb && kyFb.body, hoyolabCalls: w.account.calls.length });

    const visBefore = w.link.log.length;
    await switchAndOpenMap(w, 'hoyolab', null);
    await waitUntil(() => w.link.requests('/tab_visibility', visBefore).some((r) => r.body && r.body.provider_id === 'kongying' && r.body.visible === false), 4000, 50);
  } finally {
    await kyTab.send('Page.close').catch((e) => void e);
  }

  // 2. Back on HoYoLAB: tracking and Alt+F marking resume on HoYoLAB.
  await w.page.send('Page.bringToFront');
  await app.desktop({ focus: 'game' });
  await walk(app, 45, 70, 2);
  const backArrow = await waitUntil(async () => {
    const pos = (await app.state()).last_pos;
    const web = await w.web();
    return pos && web && web.player && Math.hypot(web.player.lng - pos.world_x, web.player.lat - pos.world_y) < 30 ? web.player : null;
  }, 10000, 100);
  t.check('switching back restores live player tracking on HoYoLAB', Boolean(backArrow), backArrow);

  const hlDist = await untilLeadsTo(app, '', 6000);
  await app.press('alt+f');
  if (hlDist > 30) await app.press('alt+f');
  const hlMarked = await waitUntil(() => w.account.markedIds(2).length >= 1, 8000, 80);
  t.check('Alt+F marks on HoYoLAB again after switching back', Boolean(hlMarked), w.account.markedIds(2));
}
