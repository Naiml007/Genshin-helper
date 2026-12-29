// Reads the pins a player created on their own account (HoYoLAB / Miyoushe "My pins", AppSample "My markers").
// Injected on demand into the map tab's MAIN world by background.js, never as a content script, so
// it costs nothing until the player asks for an export. Coordinates are canonical HoYoLAB CRS.
//
// HoYoLAB: POST get_map_spots_by_kinds answers { spots: { [kind_id]: { list: [...] } } } without paging
// (the site's own client reads it the same way); floors are `point_group_floor_id`; the description and
// picture may only come with get_map_spot_detail.
// AppSample: store.mine stays null until userMarkers.ensureMine() has loaded it.
// Kongying v3 has no player-created pins: its API only reads official markers.
(function (root) {
  'use strict';

  const MAP_IDS = [2, 7, 9, 34, 36, 37, 40];
  // The official maps: same API, separate accounts.
  const OFFICIAL_API = {
    hoyolab: 'https://sg-public-api.hoyolab.com/common/map_user/ys_obc',
    miyoushe: 'https://api-takumi.mihoyo.com/common/map_user/ys_obc'
  };
  const OFFICIAL_HOSTS = { 'act.hoyolab.com': 'hoyolab', 'act.mihoyo.com': 'miyoushe' };
  const APPSAMPLE_CDN = 'https://game-cdn.appsample.com';
  const KIND_BATCH = 20;
  const MAP_CONCURRENCY = 3;
  const DETAIL_CONCURRENCY = 4;
  const AUTH_RETCODES = new Set([-2004, -100, 10001]);

  const text = (v) => (typeof v === 'string' || typeof v === 'number' ? String(v).trim() : '');
  const httpsUrl = (v) => (text(v).startsWith('https://') ? text(v) : '');
  const errText = (err) => (err && err.message ? String(err.message) : 'Request failed');

  class AuthError extends Error {}

  async function runPool(items, size, worker) {
    let next = 0;
    const lanes = Array.from({ length: Math.min(size, items.length) }, async () => {
      while (next < items.length) await worker(items[next++]);
    });
    await Promise.all(lanes);
  }

  const HOYOLAB_LANGS = { vi: 'vi-vn', ja: 'ja-jp', ru: 'ru-ru', 'zh-hans': 'zh-cn' };

  function createReader(env) {
    const provider = env.provider;
    const officialApi = Object.prototype.hasOwnProperty.call(OFFICIAL_API, provider) ? OFFICIAL_API[provider] : '';

    // ---- HoYoLAB ----
    async function hoyolabCall(path, params, body) {
      const q = new URLSearchParams({ ...params, app_sn: 'ys_obc', lang: provider === 'miyoushe' ? 'zh-cn' : (HOYOLAB_LANGS[env.lang] || 'en-us') });
      let lastErr = null;
      for (let attempt = 0; attempt < 2; attempt += 1) {
        try {
          const headers = { 'x-rpc-map_version': '4.5' };
          if (body) headers['Content-Type'] = 'application/json';
          const res = await env.fetch(`${officialApi}${path}?${q}`, {
            method: body ? 'POST' : 'GET',
            credentials: 'include',
            // A tab restored with the browser session answers from the HTTP cache until it has finished
            // loading, which silently hid pins added since (seen live 2026-12-22).
            cache: 'no-store',
            headers,
            ...(body ? { body: JSON.stringify(body) } : {})
          });
          if (!res.ok) throw new Error(`HTTP ${res.status}`);
          const json = await res.json();
          const rc = Number(json && json.retcode);
          if (AUTH_RETCODES.has(rc)) throw new AuthError(text(json.message) || 'Login required');
          if (rc !== 0) throw new Error(text(json && json.message) || `retcode ${rc}`);
          return json.data || {};
        } catch (err) {
          if (err instanceof AuthError) throw err;
          lastErr = err;
        }
      }
      throw lastErr;
    }

    async function hoyolabSpots(mapId, kindIds) {
      const data = await hoyolabCall('/v1/map/spot/get_map_spots_by_kinds', {}, { map_id: mapId, kind_ids: kindIds });
      if (!data.spots || typeof data.spots !== 'object') {
        throw new Error('Unexpected HoYoLAB response (no spots)');
      }
      return data.spots;
    }

    function hoyolabPin(spot, kind, mapId) {
      const lat = Number(spot.y_pos);
      const lng = Number(spot.x_pos);
      if (spot.id === undefined || spot.id === null || !Number.isFinite(lat) || !Number.isFinite(lng)) return null;
      const floorId = Number(spot.point_group_floor_id) > 0 ? String(spot.point_group_floor_id) : null;
      return {
        id: `hl_custom:${spot.id}`,
        map_id: mapId,
        group: `${mapId}:${kind.id}`,
        lat,
        lng,
        name: text(spot.name) || text(kind.name),
        note: text(spot.content),
        floor_id: floorId,
        floor_group_id: floorId && Number(spot.point_group_id) > 0 ? String(spot.point_group_id) : null,
        img_url: httpsUrl(spot.spot_icon),
        icon_url: httpsUrl(kind.icon_url),
        needs_detail: spot.content === undefined || spot.spot_icon === undefined
      };
    }

    async function hoyolabMap(mapId) {
      const kindData = await hoyolabCall('/v1/map/spot_kind/get_spot_kinds', { map_id: mapId });
      const kinds = (Array.isArray(kindData.list) ? kindData.list : []).filter((k) => k && k.id !== undefined && k.id !== null);
      const spots = {};
      for (let i = 0; i < kinds.length; i += KIND_BATCH) {
        Object.assign(spots, await hoyolabSpots(mapId, kinds.slice(i, i + KIND_BATCH).map((k) => k.id)));
      }
      // A group left out of a batch answer is asked for again alone, so it is never dropped unseen.
      for (const k of kinds) {
        if (!spots[k.id]) Object.assign(spots, await hoyolabSpots(mapId, [k.id]));
      }
      const groups = [];
      const pins = [];
      let unplaced = 0;
      for (const kind of kinds) {
        const entry = spots[kind.id];
        const list = entry && Array.isArray(entry.list) ? entry.list : [];
        let count = 0;
        for (const spot of list) {
          const pin = spot && typeof spot === 'object' ? hoyolabPin(spot, kind, mapId) : null;
          if (!pin) {
            unplaced += 1;
            continue;
          }
          pins.push(pin);
          count += 1;
        }
        groups.push({
          key: `${mapId}:${kind.id}`,
          map_id: mapId,
          name: text(kind.name),
          in_game: Number(kind.is_game) === 2,
          icon_url: httpsUrl(kind.icon_url),
          count
        });
      }
      return { groups, pins, unplaced };
    }

    async function scanHoyolab(mapIds) {
      const byMap = new Map();
      let auth = null;
      await runPool(mapIds, MAP_CONCURRENCY, async (mapId) => {
        if (auth) return;
        try {
          byMap.set(mapId, await hoyolabMap(mapId));
        } catch (err) {
          if (err instanceof AuthError) auth = err;
          else byMap.set(mapId, { groups: [], pins: [], unplaced: 0, error: errText(err) });
        }
      });
      if (auth) return { ok: false, provider, authRequired: true, error: auth.message, pins: [] };
      return assemble(mapIds, byMap, 0);
    }

    async function hoyolabDetails(refs) {
      const items = {};
      const failed = [];
      await runPool(refs, DETAIL_CONCURRENCY, async (ref) => {
        try {
          const rawId = String(ref.id).replace(/^hl_custom:/, '');
          const data = await hoyolabCall('/v1/map/spot/get_map_spot_detail', { id: rawId, map_id: ref.map_id });
          const info = data.info && typeof data.info === 'object' ? data.info : data;
          if (info.id === undefined || info.id === null) throw new Error('Empty detail');
          items[ref.id] = { name: text(info.name), note: text(info.content), img_url: httpsUrl(info.spot_icon) };
        } catch (err) {
          failed.push(ref.id);
        }
      });
      return { ok: true, provider, items, failed };
    }

    // ---- AppSample ----
    async function appsampleUser(app) {
      if (app.store.getState().user) return true;
      if (!app.account || typeof app.account.ensureCloud !== 'function') return false;
      await app.account.ensureCloud();
      if (app.store.getState().user) return true;
      // Firebase restores the session just after it loads: wait for that event, not for a fixed time.
      return new Promise((done) => {
        let timer = null;
        const unsub = app.store.subscribe(() => {
          if (app.store.getState().user) finish(true);
        });
        const finish = (ok) => {
          clearTimeout(timer);
          unsub();
          done(ok);
        };
        timer = setTimeout(() => finish(false), env.authWaitMs || 4000);
      });
    }

    async function scanAppsample(mapIds) {
      const ctx = env.getContext && env.getContext();
      const app = ctx && ctx.appCtx;
      if (!app || !app.store) return { ok: false, provider, error: 'Map context not ready', pins: [] };
      if (!app.userMarkers || typeof app.userMarkers.ensureMine !== 'function') {
        return { ok: false, provider, error: 'AppSample changed: My markers not found', pins: [] };
      }
      if (!(await appsampleUser(app))) {
        return { ok: false, provider, authRequired: true, error: 'Login required', pins: [] };
      }
      // Another tab or device may have added markers since this tab loaded its list: read it again.
      if (typeof app.userMarkers.refreshMine === 'function') app.userMarkers.refreshMine();
      const loaded = await app.userMarkers.ensureMine();
      const mine = app.store.getState().mine;
      if (!loaded || !Array.isArray(mine)) {
        return { ok: false, provider, error: 'AppSample could not load My markers', pins: [] };
      }
      const labels = (app.data && app.data.ui && app.data.ui.userMarkers) || {};
      const byMap = new Map(mapIds.map((id) => [id, { groups: [], pins: [], unplaced: 0 }]));
      let routes = 0;
      for (const m of mine) {
        const slot = m && byMap.get(Number(m.mapId));
        if (!slot) continue;
        if (m.type === 'route') {
          routes += 1;
          continue;
        }
        const mapId = Number(m.mapId);
        const x = Number(m.position && m.position.x);
        const y = Number(m.position && m.position.y);
        const tf = env.transforms.getTransform('appsample', mapId);
        const canon = tf && Number.isFinite(x) && Number.isFinite(y) ? env.transforms.leafletToCanonical(tf, y, x) : null;
        if (!canon) {
          slot.unplaced += 1;
          continue;
        }
        const key = `${mapId}:${text(m.type)}`;
        let group = slot.groups.find((g) => g.key === key);
        if (!group) {
          group = { key, map_id: mapId, name: text(labels[m.type]) || text(m.type), in_game: false, icon_url: '', count: 0 };
          slot.groups.push(group);
        }
        group.count += 1;
        const layer = m.layer && Number(m.layer.floorId) > 0 ? m.layer : null;
        slot.pins.push({
          id: `appsample:${m.id}`,
          map_id: mapId,
          group: key,
          lat: canon.lat,
          lng: canon.lng,
          name: text(m.title) || group.name,
          note: text(m.body),
          floor_id: layer ? String(layer.floorId) : null,
          floor_group_id: layer && Number(layer.groupId) > 0 ? String(layer.groupId) : null,
          img_url: text(m.image).startsWith('/') ? `${APPSAMPLE_CDN}${text(m.image)}` : httpsUrl(m.image),
          icon_url: '',
          needs_detail: false
        });
      }
      return assemble(mapIds, byMap, routes);
    }

    function assemble(mapIds, byMap, skippedRoutes) {
      const out = { ok: true, provider, maps: [], groups: [], pins: [], skipped_routes: skippedRoutes };
      for (const mapId of mapIds) {
        const r = byMap.get(mapId);
        out.maps.push({ map_id: mapId, count: r.pins.length, unplaced: r.unplaced, error: r.error || '' });
        out.groups.push(...r.groups);
        for (const p of r.pins) out.pins.push(p);
      }
      if (out.maps.every((m) => m.error)) return { ...out, ok: false, error: out.maps[0].error };
      return out;
    }

    async function scan(mapIds) {
      const ids = Array.isArray(mapIds) && mapIds.length > 0 ? mapIds : MAP_IDS;
      if (officialApi) return scanHoyolab(ids);
      if (provider === 'appsample') return scanAppsample(ids);
      return { ok: false, provider, unsupported: true, error: 'This map has no player-created pins', pins: [] };
    }

    async function details(refs) {
      return officialApi ? hoyolabDetails(refs) : { ok: true, provider, items: {}, failed: [] };
    }

    return { scan, details };
  }

  function currentReader() {
    const bridge = root.__GH_BRIDGE__ || {};
    const host = String((root.location && root.location.hostname) || '');
    const provider = OFFICIAL_HOSTS[host] || String(bridge.providerId || '');
    const reader = createReader({
      provider,
      lang: root.GHI18n && typeof root.GHI18n.getLang === 'function' ? root.GHI18n.getLang() : 'en',
      fetch: (url, init) => root.fetch(url, init),
      getContext: () => (typeof bridge.getContext === 'function' ? bridge.getContext() : null),
      transforms: root.GHCoordTransform
    });
    const currentMapId = () => Number(typeof bridge.getCurrentMapId === 'function' ? bridge.getCurrentMapId() : 0) || 2;
    return { ...reader, currentMapId };
  }

  root.__GHCustomPins = { MAP_IDS, createReader, currentReader };
})(typeof globalThis !== 'undefined' ? globalThis : window);
