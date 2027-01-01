// Compares where the app says the player is with where BetterGI, an independent program, says it has just arrived.
import { readFileSync } from 'node:fs';

const CORE = new URL('../../rust/crates/gh-core/src/', import.meta.url);
/** BetterGI (x, y) to the app's map, with the very numbers the app imports BetterGI routes with. */
export function loadConversion() {
  const doc = readFileSync(new URL('route_doc.rs', CORE), 'utf8'), lib = readFileSync(new URL('lib.rs', CORE), 'utf8');
  const num = (v) => Number(v.replaceAll('_', '')), body = (name) => { const i = doc.indexOf(`fn ${name}(`); return doc.slice(i, doc.indexOf('\n}\n', i)); };
  const pins = new Map([...body('bettergi_pin_affine').matchAll(/(\d+) => \(([^)]+)\)/g)].map((m) => [Number(m[1]), m[2].split(',').map((v) => num(v.trim()))]));
  const shift = num(lib.match(/WORLD_ANCHOR_Y_OFFSET: f64 = ([-\d._]+)/)[1]), ground = body('bettergi_to_ground');
  const shifted = new Map([...ground.matchAll(/(\d+) => \(lat \+ WORLD_ANCHOR_Y_OFFSET, lng(?: - ([\d.]+))?\)/g)].map((m) => [Number(m[1]), Number(m[2] ?? 0)]));
  const direct = new Map([...ground.matchAll(/(\d+) => \(([-\d._]+) - by, ([-\d._]+) - bx\)/g)].map((m) => [Number(m[1]), [num(m[2]), num(m[3])]]));
  if (pins.size < 7 || !shifted.has(2) || direct.size < 3) throw new Error('tests/realgame: the conversion in route_doc.rs moved, update score.mjs');
  return (mapId, x, y) => {
    if (direct.has(mapId)) { const [n, e] = direct.get(mapId); return { lng: e - x, lat: n - y }; }
    const [ax, ox, ay, oy] = pins.get(mapId); return { lng: ax * x + ox - (shifted.get(mapId) ?? 0), lat: ay * y + oy + (shifted.has(mapId) ? shift : 0) };
  };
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

/** The farm spots of a followed route that BetterGI reached, and whether the app passed them. Stop ids end with the point's own id in the file. */
export function passedSpots(route, arrivals) {
  const spots = new Map();
  for (const a of arrivals) {
    if (a.at < route.from || a.at > (route.to ?? Infinity)) continue;
    // One place can be listed several times (fight, then pick up); the app keeps one farm spot for it.
    for (const p of route.positions) {
      const stop = Math.abs(p.x - a.x) < 0.06 && Math.abs(p.y - a.y) < 0.06 && route.stops[p.id];
      if (stop && stop.kind === 'collectible') spots.set(p.id, { id: p.id, at: a.at, passed: stop.passed });
    }
  }
  return [...spots.values()];
}

const mid = (v) => { const s = [...v].sort((a, b) => a - b); return s.length ? s[s.length >> 1] : NaN; };
const r1 = (v) => Math.round(v * 10) / 10;

/**
 * BetterGI reports an arrival a little early, so every distance holds a part that points the way the player walks.
 * Least squares splits error = pull + early * walking direction; only the pull is the app's (or the conversion's) fault.
 */
function pullOf(off, poses) {
  const rows = [];
  for (const o of off) {
    const now = poses.findLast((p) => p.at <= o.at), before = now && poses.findLast((p) => p.at < now.at - 600 && p.at > now.at - 2000);
    const dx = before ? now.lng - before.lng : 0, dy = before ? now.lat - before.lat : 0, d = Math.hypot(dx, dy);
    if (d >= 2) rows.push({ e: o.east, n: o.north, u: dx / d, v: dy / d });
  }
  const avg = (f) => rows.reduce((t, r) => t + f(r), 0) / rows.length, u = avg((r) => r.u), v = avg((r) => r.v), e = avg((r) => r.e), n = avg((r) => r.n);
  const early = (avg((r) => r.u * r.e + r.v * r.n) - u * e - v * n) / (1 - u * u - v * v);
  return { walking: rows.length, early, east: e - early * u, north: n - early * v };
}

/** poses: { at, map_id, lat, lng } from the app. The app is right when nothing pulls to one side and most arrivals lie within reach. */
export function score(poses, arrivals, convert) {
  const off = []; let blind = 0, k = 0;
  for (const a of arrivals) {
    while (k + 1 < poses.length && Math.abs(poses[k + 1].at - a.at) <= Math.abs(poses[k].at - a.at)) k++;
    const p = poses[k];
    if (!p || Math.abs(p.at - a.at) > 700) { blind++; continue; }
    const want = convert(p.map_id, a.x, a.y), miss = (q) => Math.hypot(want.lng - q.lng, want.lat - q.lat);
    // The app passes a farm spot the moment it sees the player within 5 m, not when BetterGI reports it.
    const closest = Math.min(...poses.filter((q) => Math.abs(q.at - a.at) < 3000).map(miss));
    off.push({ at: a.at, east: want.lng - p.lng, north: want.lat - p.lat, closest });
  }
  const pull = pullOf(off, poses), near = off.filter((o) => o.closest <= 5).length;
  const checks = [
    ['enough arrivals on the move to judge', pull.walking >= 10, `${pull.walking} of 10`],
    ['the app knows the place when BetterGI arrives', blind <= arrivals.length * 0.15, `${off.length} of ${arrivals.length}`],
    ['no pull to one side', Math.hypot(pull.east, pull.north) <= 2, `east ${r1(pull.east)} m, north ${r1(pull.north)} m (BetterGI reports ${r1(pull.early)} m early)`],
    ['comes within the 5 m the farm auto-pass needs', near >= off.length * 0.9, `${near} of ${off.length}`],
  ];
  return { off, checks, median: r1(mid(off.map((o) => o.closest))) };
}
