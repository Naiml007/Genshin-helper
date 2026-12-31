// Compares where the app says the player is with where BetterGI, an independent program, says it has just arrived.
import { readFileSync } from 'node:fs';

const CORE = new URL('../../rust/crates/gh-core/src/', import.meta.url);
/** BetterGI (x, y) to the app's map, with the very numbers the app imports BetterGI routes with. */
export function loadConversion() {
  const doc = readFileSync(new URL('route_doc.rs', CORE), 'utf8'), lib = readFileSync(new URL('lib.rs', CORE), 'utf8');
  const body = doc.slice(doc.indexOf('pub fn bettergi_to_hoyolab'), doc.indexOf('fn bettergi_ground_shift')), num = (v) => Number(v.replaceAll('_', ''));
  const maps = new Map([...body.matchAll(/(\d+) => \(([^)]+)\)/g)].map((m) => [Number(m[1]), m[2].split(',').map((v) => num(v.trim()))]));
  const shift = num(lib.match(/WORLD_ANCHOR_Y_OFFSET: f64 = ([-\d._]+)/)[1]), ids = lib.match(/WORLD_ANCHOR_MAP_IDS[^=]*= \[([^\]]+)\]/)[1].split(',').map(Number);
  if (maps.size < 7 || !Number.isFinite(shift)) throw new Error('tests/realgame: the conversion in route_doc.rs moved, update score.mjs');
  return (mapId, x, y) => { const [ax, ox, ay, oy] = maps.get(mapId); return { lng: ax * x + ox, lat: ay * y + oy + (ids.includes(mapId) ? shift : 0) }; };
}

/** What BetterGI logged: arrivals at a point (local ms, game x and y) and the routes it started. */
export function readBetterGi(text, dayStartMs) {
  const arrivals = [], routes = []; let at = 0, goal = null;
  for (const line of text.split(/\r?\n/)) {
    const t = line.match(/^\[(\d+):(\d+):(\d+)\.(\d+)\]/);
    if (t) { at = dayStartMs + ((+t[1] * 60 + +t[2]) * 60 + +t[3]) * 1000 + +t[4]; continue; }
    const g = line.match(/位置\("(-?[\d.]+)","(-?[\d.]+)"\)/);
    if (g) goal = [+g[1], +g[2]];
    else if (line.includes('到达路径点附近') && goal) arrivals.push({ at, x: goal[0], y: goal[1] });
    const r = line.match(/开始执行路线: (.+\.json)/);
    if (r) { routes.push({ at, file: r[1].trim() }); goal = null; }
  }
  return { arrivals, routes };
}

/** The farm spots of a followed route that BetterGI reached, and whether the app passed them. Stop ids end with the raw position's index. */
export function passedSpots(route, arrivals) {
  const spots = new Map();
  for (const a of arrivals) {
    if (a.at < route.from || a.at > (route.to ?? Infinity)) continue;
    const i = route.positions.findIndex(([x, y]) => Math.abs(x - a.x) < 0.06 && Math.abs(y - a.y) < 0.06), stop = route.stops[i];
    if (stop?.kind === 'collectible') spots.set(i, { passed: stop.passed });
  }
  return [...spots.values()];
}

const mid = (v) => { const s = [...v].sort((a, b) => a - b); return s.length ? s[s.length >> 1] : NaN; };
const r1 = (v) => Math.round(v * 10) / 10;

/** poses: { at, map_id, lat, lng } from the app. The app is right when nothing pulls to one side and most arrivals lie within reach. */
export function score(poses, arrivals, convert) {
  const off = []; let blind = 0, k = 0;
  for (const a of arrivals) {
    while (k + 1 < poses.length && Math.abs(poses[k + 1].at - a.at) <= Math.abs(poses[k].at - a.at)) k++;
    const p = poses[k];
    if (!p || Math.abs(p.at - a.at) > 700) { blind++; continue; }
    const want = convert(p.map_id, a.x, a.y);
    off.push({ at: a.at, east: want.lng - p.lng, north: want.lat - p.lat });
  }
  const east = mid(off.map((o) => o.east)), north = mid(off.map((o) => o.north)), far = off.map((o) => Math.hypot(o.east, o.north)), near = far.filter((d) => d <= 5).length;
  const checks = [
    ['enough arrivals to judge', off.length >= 15, `${off.length} of 15`],
    ['the app knows the place when BetterGI arrives', blind <= arrivals.length * 0.15, `${off.length} of ${arrivals.length}`],
    ['no pull to one side', Math.hypot(east, north) <= 2.5, `east ${r1(east)} m, north ${r1(north)} m`],
    ['within the 5 m the farm auto-pass needs', near >= off.length * 0.8, `${near} of ${off.length}`],
  ];
  return { off, checks, median: r1(mid(far)) };
}
