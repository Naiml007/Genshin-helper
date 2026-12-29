// Cases for extension/custom_pins.js, run by tests/multimap_unit.mjs. The HoYoLAB answers copy the
// shape the live site's own client reads: data.spots is an object keyed by kind id, floors are
// point_group_floor_id, and content / spot_icon may only come with get_map_spot_detail.
// GH_CUSTOM_PINS_PATH overrides the file under test (for seeded-fault proofs).
import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import vm from 'node:vm';

export async function runCustomPinsCases({ root, coord, record }) {
  const path = process.env.GH_CUSTOM_PINS_PATH
    ? resolve(process.env.GH_CUSTOM_PINS_PATH)
    : join(root, 'extension', 'custom_pins.js');
  const sandbox = { URLSearchParams, setTimeout, clearTimeout };
  vm.createContext(sandbox);
  vm.runInContext(readFileSync(path, 'utf8'), sandbox, { filename: path });
  const { createReader, MAP_IDS } = sandbox.__GHCustomPins;

  const spot = (id, extra = {}) => ({ id, x_pos: id + 0.5, y_pos: -id, status: 1, content: `note ${id}`, spot_icon: '', ...extra });
  const site = {
    2: [
      { id: 11, name: 'Chests', is_game: 1, icon_url: 'https://x/i.png', list: Array.from({ length: 1200 }, (_, i) => spot(i + 1)) },
      { id: 12, name: 'Synced', is_game: 2, list: [spot(5001)] },
      { id: 13, name: 'Empty', is_game: 1, list: [] }
    ],
    40: [{ id: 21, name: 'Moon', is_game: 1, list: [
      spot(9001, { point_group_id: 7, point_group_floor_id: 286, spot_icon: 'https://x/p.jpg' }),
      { id: 9002, x_pos: 1, y_pos: 2, status: 1 }
    ] }]
  };
  const calls = [];
  const hoyolab = (over = {}) => createReader({
    provider: over.provider || 'hoyolab',
    lang: 'vi',
    fetch: async (url, init) => {
      const u = new URL(url);
      const body = init.body ? JSON.parse(init.body) : null;
      calls.push({ host: u.host, cache: init.cache, path: u.pathname, lang: u.searchParams.get('lang'), body });
      const answer = (data, retcode = 0) => ({ ok: true, status: 200, json: async () => ({ retcode, message: 'm', data }) });
      const mapId = body ? body.map_id : Number(u.searchParams.get('map_id'));
      const forced = over.answer && over.answer(u.pathname, mapId, body, answer);
      if (forced) return forced;
      const kinds = site[mapId] || [];
      if (u.pathname.endsWith('/get_spot_kinds')) return answer({ list: kinds.map(({ list, ...k }) => k) });
      if (u.pathname.endsWith('/get_map_spots_by_kinds')) {
        return answer({ spots: Object.fromEntries(kinds.filter((k) => body.kind_ids.includes(k.id)).map((k) => [k.id, { list: k.list }])) });
      }
      if (u.pathname.endsWith('/get_map_spot_detail')) {
        const id = Number(u.searchParams.get('id'));
        return id === 9002 ? answer({ id, content: 'detail note', spot_icon: 'https://x/d.jpg' }) : answer(null, -1);
      }
      throw new Error(`unexpected ${url}`);
    }
  });

  {
    const r = await hoyolab().scan();
    const count = (k) => (r.groups.find((g) => g.key === k) || {}).count;
    record('custom_pins_hoyolab_all_maps_no_cap', r.ok && r.pins.length === 1203 && count('2:11') === 1200 && count('40:21') === 2 && count('2:13') === 0,
      `ok=${r.ok} pins=${r.pins.length} groups=${JSON.stringify(r.groups.map((g) => [g.key, g.count]))}`);
    record('custom_pins_hoyolab_every_map_asked', r.maps.length === MAP_IDS.length && r.maps.every((m) => !m.error), JSON.stringify(r.maps));
    record('custom_pins_hoyolab_in_game_flag', r.groups.find((g) => g.key === '2:12').in_game === true && r.groups.find((g) => g.key === '2:11').in_game === false, 'is_game 2 = synced from the game');
    const p = r.pins.find((x) => x.id === 'hl_custom:9001');
    record('custom_pins_hoyolab_fields', p && p.lat === -9001 && p.lng === 9001.5 && p.map_id === 40 && p.floor_id === '286' && p.floor_group_id === '7' &&
      p.note === 'note 9001' && p.img_url === 'https://x/p.jpg' && p.name === 'Moon' && p.needs_detail === false, JSON.stringify(p));
    record('custom_pins_hoyolab_language', calls.every((c) => c.lang === 'vi-vn'), 'lang follows the app language');
    record('custom_pins_hoyolab_never_from_http_cache', calls.every((c) => c.cache === 'no-store'), 'a session-restored tab answers from the cache while it loads');
    record('custom_pins_hoyolab_host', calls.every((c) => c.host === 'sg-public-api.hoyolab.com'), 'the HoYoLAB account is read from HoYoLAB');
    const before = calls.length;
    const cn = await hoyolab({ provider: 'miyoushe' }).scan();
    const cnCalls = calls.slice(before);
    record('custom_pins_miyoushe', cn.ok && cn.provider === 'miyoushe' && cn.pins.length === 1203 &&
      cnCalls.length > 0 && cnCalls.every((c) => c.host === 'api-takumi.mihoyo.com' && c.lang === 'zh-cn'),
      `provider=${cn.provider} pins=${cn.pins.length} hosts=${[...new Set(cnCalls.map((c) => c.host))]}`);
    calls.length = before;
    const missing = r.pins.filter((x) => x.needs_detail);
    const d = await hoyolab().details([...missing, { id: 'hl_custom:9999', map_id: 40 }]);
    record('custom_pins_hoyolab_details', missing.length === 1 && d.items['hl_custom:9002'].note === 'detail note' &&
      d.items['hl_custom:9002'].img_url === 'https://x/d.jpg' && d.failed.length === 1 && d.failed[0] === 'hl_custom:9999', JSON.stringify(d));
  }
  {
    const r = await hoyolab({ answer: (p, mapId, body, answer) =>
      (p.endsWith('/get_map_spots_by_kinds') && mapId === 2 && body.kind_ids.length > 1 ? answer({ spots: { 12: { list: [spot(5001)] } } }) : null) }).scan([2]);
    record('custom_pins_hoyolab_omitted_group_asked_again', r.ok && r.pins.length === 1201, `pins=${r.pins.length}`);
  }
  {
    let tries = 0;
    const r = await hoyolab({ answer: (p, mapId) => (mapId === 40 && ++tries ? { ok: false, status: 500, json: async () => ({}) } : null) }).scan();
    const bad = r.maps.find((m) => m.map_id === 40);
    record('custom_pins_hoyolab_failed_map_reported', r.ok && r.pins.length === 1201 && bad.error === 'HTTP 500' && tries === 2, `tries=${tries} ${JSON.stringify(bad)}`);
  }
  {
    const r = await hoyolab({ answer: (p, m, b, answer) => (p.endsWith('/get_map_spots_by_kinds') ? answer({}) : null) }).scan([2]);
    record('custom_pins_hoyolab_shape_change_is_an_error', r.ok === false && /no spots/.test(r.error), JSON.stringify(r.maps));
  }
  {
    const r = await hoyolab({ answer: (p, m, b, answer) => answer(null, -2004) }).scan();
    record('custom_pins_hoyolab_signed_out', r.ok === false && r.authRequired === true, JSON.stringify(r));
  }

  const appsample = ({ user = { uid: 'u' }, lateUser = false, mine = [], loadOk = true, stale = false } = {}) => {
    let state = { user: lateUser ? null : user, mine: stale ? [] : null };
    let loaded = stale ? Promise.resolve(true) : null;
    const subs = new Set();
    const store = {
      getState: () => state,
      setState: (p) => { state = { ...state, ...p }; for (const f of subs) f(); },
      subscribe: (f) => { subs.add(f); return () => subs.delete(f); }
    };
    const appCtx = {
      store,
      account: { ensureCloud: async () => { if (lateUser) setTimeout(() => store.setState({ user }), 5); } },
      data: { ui: { userMarkers: { todo: 'To do' } } },
      // Same caching as the site: ensureMine() keeps its first answer until refreshMine() drops it.
      userMarkers: {
        ensureMine() { return (loaded ??= (async () => { if (loadOk) store.setState({ mine }); return loadOk; })()); },
        refreshMine() { loaded = null; this.ensureMine(); }
      }
    };
    return createReader({ provider: 'appsample', getContext: () => ({ appCtx }), transforms: coord, authWaitMs: 40 });
  };
  const at = (mapId, lat, lng) => {
    const [y, x] = coord.canonicalToLeaflet(coord.getTransform('appsample', mapId), lat, lng);
    return { x, y };
  };
  const mine = [
    { id: 100000001, mapId: 2, type: 'todo', title: 'Chest', body: 'behind rock', image: '/u/a.jpg', position: at(2, -550, -1050), layer: null },
    { id: 100000002, mapId: 40, type: 'todo', title: 'Moon chest', body: '', position: at(40, 100, 200), layer: { groupId: 200, floorId: 286 } },
    { id: 100000003, mapId: 2, type: 'route', title: 'R', position: at(2, 0, 0) },
    { id: 100000004, mapId: 2, type: 'todo', title: 'No place' }
  ];
  {
    const r = await appsample({ mine, lateUser: true }).scan();
    const [a, b] = r.pins;
    record('custom_pins_appsample_loads_all_maps', r.ok && r.pins.length === 2 && r.skipped_routes === 1 && r.maps.find((m) => m.map_id === 2).unplaced === 1, JSON.stringify(r));
    record('custom_pins_appsample_fields', a && Math.abs(a.lat + 550) < 0.01 && Math.abs(a.lng + 1050) < 0.01 && a.note === 'behind rock' &&
      a.img_url === 'https://game-cdn.appsample.com/u/a.jpg' && b.floor_id === '286' && b.map_id === 40 && r.groups[0].name === 'To do', JSON.stringify(r.pins));
  }
  {
    const r = await appsample({ mine, stale: true }).scan();
    record('custom_pins_appsample_rereads_stale_list', r.ok && r.pins.length === 2, `pins=${r.pins.length} (list cached before another tab added pins)`);
  }
  {
    const out = await appsample({ user: null }).scan();
    record('custom_pins_appsample_signed_out', out.ok === false && out.authRequired === true, JSON.stringify(out));
    const bad = await appsample({ loadOk: false }).scan();
    record('custom_pins_appsample_load_failure_is_an_error', bad.ok === false && !bad.authRequired, JSON.stringify(bad));
    const ky = await createReader({ provider: 'kongying' }).scan();
    record('custom_pins_kongying_unsupported', ky.ok === false && ky.unsupported === true, JSON.stringify(ky));
  }
}
