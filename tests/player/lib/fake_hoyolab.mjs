// A signed-in HoYoLAB account that exists only in this process: the Interactive Map stays the real,
// live page, but the requests that need an account are answered here from an in-memory store (CDP
// Fetch). Everything else goes to the network untouched. All account values are invented; the shapes
// were read from the live API and from the page's own bundle on 2026-12-25.
import { fulfillJson } from './cdp.mjs';

const MAP_USER = 'https://sg-public-api.hoyolab.com/common/map_user/ys_obc';
// Not numeric on purpose, so it can never be a real account id.
const UID = 'gh-fake-account';
// Batch size the extension must respect (CLAUDE.md, Cross-Map Progress Importer).
const MAX_BATCH = 100;
// What the browser of a returning player holds in localStorage. Without it the page's tutorial, its
// "Select Character" dialog and its update log cover the map and swallow every real click.
const SEEN_BEFORE = {
  'user-guide-passed': 'true',
  'user-guide-area-passed': 'true',
  'user-guide-underground-passed': 'true',
  'entrance-guide-passed': 'true',
  'marker-layered-exploration-guide-passed': 'true',
  'layered-exploration-guide-passed': 'true',
  'elevator-guide-passed': 'true',
  'setting-guide-passed': 'true',
  'inventory-guide-passed': 'true',
  'async-announcement-hidden-ts': String(Date.now()),
  // The page writes this key without the suffix but reads it with the suffix.
  [`${UID}:role-modal-shown_cache_by_act.hoyolab/ys/app/interactive-map/index.html`]: '{"data":true}',
};

// Installs the fake on a page session, before the page navigates to HoYoLAB. It owns the Fetch domain
// of that session. `marked` seeds the store: { 2: [pinId, ...] }. Pass `shared` from another tab's
// returned handle to share one in-memory account store across multiple map tabs.
export async function installFakeAccount(page, { marked = {}, shared = null, uid = UID } = {}) {
  let accountUid = String(uid || UID);
  const seenBefore = {
    ...SEEN_BEFORE,
    [`${accountUid}:role-modal-shown_cache_by_act.hoyolab/ys/app/interactive-map/index.html`]: '{"data":true}',
  };
  const state = shared || {
    store: new Map(), // mapId -> Map(pointId -> mark record id)
    calls: [], // mark changes only, in order: { endpoint, map_id, ids, is_delete, ok }
    failures: new Map(), // endpoint -> queued failNext() options
    reqWaiters: [], // { match: Set<string>, resolve, timer }
    pages: new Set(),
    offline: false,
    nextRecordId: 1,
  };
  const { store, calls, failures, reqWaiters, pages } = state;
  pages.add(page);
  const marksOf = (mapId) => {
    if (!store.has(Number(mapId))) store.set(Number(mapId), new Map());
    return store.get(Number(mapId));
  };
  const setMark = (mapId, pointId, on) => {
    const marks = marksOf(mapId);
    if (!on) marks.delete(Number(pointId));
    else if (!marks.has(Number(pointId))) marks.set(Number(pointId), state.nextRecordId++);
    return marks.get(Number(pointId));
  };
  for (const [mapId, ids] of Object.entries(marked)) for (const id of ids) setMark(mapId, id, true);

  // URL -> data(body, query), or for mark changes the list of { point_id, is_delete } plus data().
  const single = (isDelete) => ({
    changes: (b) => [{ point_id: b.point_id, is_delete: isDelete }],
    // The page takes `data.id` as the new mark record and treats a missing id as "unmarked".
    data: (b) => (isDelete ? {} : { id: marksOf(b.map_id).get(Number(b.point_id)) }),
  });
  const routes = {
    'https://passport-api-sg.hoyolab.com/account/ma-passport/token/verifyLToken': {
      data: () => ({
        user_info: { aid: accountUid, mid: accountUid, account_name: '', email: '', is_email_verify: 0, country: '', links: [], is_adult: 1 },
        tokens: [],
        ext_user_info: { guardian_email: '', birth: '0' },
      }),
    },
    'https://bbs-api-os.hoyolab.com/community/painter/wapi/user/full': {
      data: () => ({
        user_info: {
          uid: accountUid, nickname: 'Virtual Player', introduce: '', avatar: '', avatar_url: '', gender: 0, certification: null,
          community_info: { is_realname: false, agree_status: true, silent_end_time: 0, forbid_end_time: 0, info_upd_time: 0 },
        },
      }),
    },
    [`${MAP_USER}/v1/user/info`]: { data: () => ({ share_award_received: false }) },
    [`${MAP_USER}/v1/map/map_label_refresh_red_point`]: { data: () => ({ red_point_cnt: 0 }) },
    [`${MAP_USER}/v1/map/map_label_refresh_info`]: { data: () => ({ info: [] }) },
    [`${MAP_USER}/v1/map/contribution_notify`]: { data: () => ({ points: [] }) },
    [`${MAP_USER}/v1/map/spot_kind/get_spot_kinds`]: { data: () => ({ list: [], is_sync: false, already_share: false }) },
    [`${MAP_USER}/v1/map/spot/get_map_spots_by_kinds`]: { data: () => ({ spots: {} }) },
    [`${MAP_USER}/v1/map/point/mark_map_point_list`]: {
      // label_id only feeds the "marked / total" counters of the page's filter panel.
      data: (b, q) => ({ list: [...marksOf(q.get('map_id'))].map(([point_id, id]) => ({ id, point_id, label_id: 0 })) }),
    },
    // The button of the page's own pin popup.
    [`${MAP_USER}/v1/map/point/add_mark_map_point`]: single(false),
    [`${MAP_USER}/v1/map/point/new_del_mark_map_point`]: single(true),
    // The extension's direct path, the importer and the page's batch mode.
    [`${MAP_USER}/v1/map/point/batch_mark_map_point`]: { changes: (b) => b.list || [], data: () => ({}) },
  };
  const nameOf = (url) => url.slice(url.lastIndexOf('/') + 1);

  const answer = async ({ requestId, request }) => {
    if (state.offline) {
      return page.send('Fetch.failRequest', { requestId, errorReason: 'InternetDisconnected' }).catch((err) => { void err; });
    }
    const url = new URL(request.url);
    const key = url.origin + url.pathname;
    const route = routes[key];
    if (!route) return page.send('Fetch.continueRequest', { requestId }).catch((err) => { void err; });
    const header = (name) => (Object.entries(request.headers).find(([k]) => k.toLowerCase() === name) || [])[1];
    const cors = { 'Access-Control-Allow-Origin': header('origin') || 'https://act.hoyolab.com', 'Access-Control-Allow-Credentials': 'true' };
    if (request.method === 'OPTIONS') {
      return fulfillJson(page, requestId, undefined, {
        status: 204,
        headers: { ...cors, 'Access-Control-Allow-Methods': 'GET, POST, OPTIONS', 'Access-Control-Allow-Headers': header('access-control-request-headers') || '*' },
      });
    }

    const endpoint = nameOf(key);
    const body = request.postData ? JSON.parse(request.postData) : {};
    for (let i = reqWaiters.length - 1; i >= 0; i--) {
      if (reqWaiters[i].match.has(endpoint)) {
        const w = reqWaiters.splice(i, 1)[0];
        clearTimeout(w.timer);
        w.resolve({ endpoint, requestId, body });
      }
    }
    const fail = (failures.get(endpoint) || []).shift() || {};
    let { status = 200, retcode = 0, message } = fail;
    const changes = route.changes && route.changes(body);
    if (changes && changes.length > MAX_BATCH && !retcode) { retcode = -1; message = `more than ${MAX_BATCH} points`; }
    const ok = status === 200 && retcode === 0;
    if (changes) {
      if (ok) for (const c of changes) setMark(body.map_id, c.point_id, !c.is_delete);
      const deletes = new Set(changes.map((c) => Boolean(c.is_delete)));
      calls.push({
        endpoint, map_id: Number(body.map_id), ids: changes.map((c) => Number(c.point_id)),
        is_delete: deletes.size === 1 ? [...deletes][0] : changes.map((c) => Boolean(c.is_delete)), ok,
      });
    }
    // The answer is fixed before the delay: a slow server has still taken the change.
    const reply = ok ? { retcode: 0, message: 'OK', data: route.data(body, url.searchParams) }
      : { retcode: retcode || -1, message: message || 'fake server error', data: null };
    if (fail.delayMs) await new Promise((r) => setTimeout(r, fail.delayMs));
    return fulfillJson(page, requestId, reply, { status, headers: cors });
  };

  const onlinePatterns = Object.keys(routes).map((url) => ({ urlPattern: `${url}*` }));
  const offlinePatterns = [{ urlPattern: 'https://*.hoyolab.com/*' }, { urlPattern: 'https://*.hoyoverse.com/*' }];
  const applyFetchMode = async (p) => {
    await p.send('Fetch.enable', { patterns: state.offline ? offlinePatterns : onlinePatterns }).catch((err) => { void err; });
  };

  page.on((method, params) => { if (method === 'Fetch.requestPaused') answer(params); });
  await applyFetchMode(page);
  await page.send('Page.addScriptToEvaluateOnNewDocument', {
    source: `if (location.host === 'act.hoyolab.com') Object.assign(localStorage, ${JSON.stringify(seenBefore)});`,
  });
  // The importer names the account after this cookie (readable by scripts on the real site too).
  await page.send('Network.setCookie', { name: 'ltuid_v2', value: accountUid, domain: '.hoyolab.com', path: '/', secure: true });

  const handle = {
    get uid() { return accountUid; },
    shared: state,
    markedIds: (mapId) => [...marksOf(mapId).keys()],
    calls,
    // The next request to `endpoint` (last path segment, e.g. 'add_mark_map_point') is answered with
    // this HTTP status and/or retcode, and/or late. An error leaves the store unchanged. Calls queue up.
    failNext(endpoint, options) {
      if (!Object.keys(routes).some((url) => nameOf(url) === endpoint)) throw new Error(`failNext: unknown endpoint ${endpoint}`);
      failures.set(endpoint, [...(failures.get(endpoint) || []), options]);
    },
    async setOffline(offline) {
      state.offline = Boolean(offline);
      await Promise.all([...pages].map((p) => applyFetchMode(p)));
    },
    waitNextRequest(endpointOrList, timeoutMs = 8000) {
      const match = new Set(Array.isArray(endpointOrList) ? endpointOrList : [endpointOrList]);
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
          const idx = reqWaiters.findIndex((w) => w.resolve === resolve);
          if (idx >= 0) reqWaiters.splice(idx, 1);
          reject(new Error(`fake account saw no request to ${[...match].join('|')} within ${timeoutMs} ms`));
        }, timeoutMs);
        reqWaiters.push({ match, resolve, timer });
      });
    },
    setAccountCookie: (newUid) => page.send('Network.setCookie', { name: 'ltuid_v2', value: String(newUid), domain: '.hoyolab.com', path: '/', secure: true }),
    async setAccount(newUid, { marked: nextMarked = null } = {}) {
      accountUid = String(newUid || UID);
      if (nextMarked !== null) {
        store.clear();
        for (const [mapId, ids] of Object.entries(nextMarked)) for (const id of ids) setMark(mapId, id, true);
      }
      await page.send('Network.setCookie', { name: 'ltuid_v2', value: accountUid, domain: '.hoyolab.com', path: '/', secure: true });
      await page.eval(`try { localStorage.setItem(${JSON.stringify(`${accountUid}:role-modal-shown_cache_by_act.hoyolab/ys/app/interactive-map/index.html`)}, '{"data":true}'); } catch (_) {}`).catch(() => {});
    },
    detach: () => { pages.delete(page); },
  };
  return handle;
}

const MIYOUSHE_MAP_USER = 'https://api-takumi.mihoyo.com/common/map_user/ys_obc';
const MIYOUSHE_PAGE_URL = 'https://act.mihoyo.com/ys/app/interactive-map/';
const MIYOUSHE_HTML = '<!doctype html><html><head><meta charset="utf-8"><title>Miyoushe Interactive Map Fixture</title></head><body><div id="root"></div></body></html>';

// Offline fake-account Miyoushe tab: serves a minimal interactive-map document on act.mihoyo.com
// and answers api-takumi.mihoyo.com/common/map_user/ys_obc/* from an in-memory mark store.
export async function installFakeMiyoushe(page, { marked = {}, uid = 'gh-fake-miyoushe' } = {}) {
  const accountUid = String(uid || 'gh-fake-miyoushe');
  const store = new Map();
  const calls = [];
  const requests = [];
  let nextRecordId = 1;

  const marksOf = (mapId) => {
    if (!store.has(Number(mapId))) store.set(Number(mapId), new Map());
    return store.get(Number(mapId));
  };
  const setMark = (mapId, pointId, on) => {
    const marks = marksOf(mapId);
    if (!on) marks.delete(Number(pointId));
    else if (!marks.has(Number(pointId))) marks.set(Number(pointId), nextRecordId++);
    return marks.get(Number(pointId));
  };
  for (const [mapId, ids] of Object.entries(marked)) for (const id of ids) setMark(mapId, id, true);

  const answer = async ({ requestId, request, resourceType }) => {
    const url = new URL(request.url);
    if (request.url.startsWith(MIYOUSHE_PAGE_URL)) {
      const isDoc = resourceType === 'Document' || url.pathname.endsWith('.html') || url.pathname.endsWith('/');
      return page.send('Fetch.fulfillRequest', {
        requestId,
        responseCode: isDoc ? 200 : 204,
        responseHeaders: isDoc ? [{ name: 'Content-Type', value: 'text/html; charset=utf-8' }] : [],
        body: isDoc ? Buffer.from(MIYOUSHE_HTML, 'utf8').toString('base64') : '',
      }).catch(() => {});
    }
    if (request.url.startsWith(MIYOUSHE_MAP_USER)) {
      const header = (name) => (Object.entries(request.headers || {}).find(([k]) => k.toLowerCase() === name) || [])[1];
      const cors = {
        'Access-Control-Allow-Origin': header('origin') || 'https://act.mihoyo.com',
        'Access-Control-Allow-Credentials': 'true',
      };
      if (request.method === 'OPTIONS') {
        return fulfillJson(page, requestId, undefined, {
          status: 204,
          headers: {
            ...cors,
            'Access-Control-Allow-Methods': 'GET, POST, OPTIONS',
            'Access-Control-Allow-Headers': header('access-control-request-headers') || '*',
          },
        });
      }
      const endpoint = url.pathname.slice(url.pathname.lastIndexOf('/') + 1);
      const body = request.postData ? JSON.parse(request.postData) : {};
      requests.push({
        url: request.url,
        host: url.host,
        pathname: url.pathname,
        endpoint,
        method: request.method,
        lang: url.searchParams.get('lang'),
        bodyLang: body.lang ?? null,
        appSn: url.searchParams.get('app_sn') || body.app_sn || null,
      });
      if (endpoint === 'mark_map_point_list') {
        const list = [...marksOf(url.searchParams.get('map_id'))].map(([point_id, id]) => ({ id, point_id, label_id: 0 }));
        return fulfillJson(page, requestId, { retcode: 0, message: 'OK', data: { list } }, { headers: cors });
      }
      if (endpoint === 'batch_mark_map_point') {
        const changes = Array.isArray(body.list) ? body.list : [];
        const ok = changes.length <= MAX_BATCH;
        if (ok) {
          for (const c of changes) setMark(body.map_id, c.point_id, !c.is_delete);
        }
        const deletes = new Set(changes.map((c) => Boolean(c.is_delete)));
        calls.push({
          endpoint,
          map_id: Number(body.map_id),
          ids: changes.map((c) => Number(c.point_id)),
          is_delete: deletes.size === 1 ? [...deletes][0] : changes.map((c) => Boolean(c.is_delete)),
          ok,
        });
        const reply = ok
          ? { retcode: 0, message: 'OK', data: {} }
          : { retcode: -1, message: `more than ${MAX_BATCH} points`, data: null };
        return fulfillJson(page, requestId, reply, { headers: cors });
      }
      return fulfillJson(page, requestId, { retcode: 0, message: 'OK', data: {} }, { headers: cors });
    }
    return page.send('Fetch.continueRequest', { requestId }).catch(() => {});
  };

  page.on((method, params) => { if (method === 'Fetch.requestPaused') answer(params); });
  await page.send('Fetch.enable', {
    patterns: [
      { urlPattern: `${MIYOUSHE_PAGE_URL}*` },
      { urlPattern: `${MIYOUSHE_MAP_USER}*` },
    ],
  });
  await page.send('Network.setCookie', { name: 'ltuid_v2', value: accountUid, domain: '.mihoyo.com', path: '/', secure: true });

  return {
    uid: accountUid,
    markedIds: (mapId) => [...marksOf(mapId).keys()],
    calls,
    requests,
  };
}
