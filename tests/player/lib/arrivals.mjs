// Teleports in real time. `gh-sim qa` already checks every position, but on the recording's clock:
// a search that takes 3 s of real time looks instant there. Here the clock is the player's.
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { PATHS } from './app.mjs';

const lines = (session, file) => readFileSync(join(PATHS.sessions, session, file), 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l));
const far = (a, b) => Math.hypot(a.x - b.x, a.y - b.y);
const arrivalsCache = new Map();

/** Every teleport of a recording: when M was open, and the first frame the blessed replay knew the new place. */
export function arrivalsOf(session) {
  const cached = arrivalsCache.get(session);
  if (cached) return cached;
  const meta = lines(session, 'meta.jsonl');
  const poses = lines(session, 'blessed_poses.jsonl');
  const at = (frame) => {
    const p = poses[frame - 1];
    return p && p.world_x !== null && p.state === 'TRACKING' ? { map: p.map_id, x: p.world_x, y: p.world_y } : null;
  };
  const arrivals = [];
  let before = null;
  let mapOpen = 1;
  for (let f = 1; f <= poses.length; f++) {
    if (meta[f - 1].mode === 'map_m') { if (f > 1 && meta[f - 2].mode !== 'map_m') mapOpen = f; continue; }
    const here = at(f);
    if (!here) continue;
    if (before && (here.map !== before.map || far(here, before) > 150)) arrivals.push({ mapOpen, frame: f, from: before.map, to: here.map });
    before = here;
  }
  const result = { at, arrivals, frames: poses.length, ts: (f) => meta[f - 1].ts };
  arrivalsCache.set(session, result);
  return result;
}

/**
 * Waits for the web map to show the arrow at `want` on map `a.to`, and notes where the time went:
 * when the app first told the page about the new map, when the page switched maps, and the slowest
 * read of the page (a starved browser answers late).
 */
export async function webArrival(w, t, name, a, want, started, timeoutMs = 8000) {
  const seen = { page: null, readMax: 0 };
  const atPlace = (ev) => ev && Number(ev.map_id) === a.to && Number.isFinite(Number(ev.lng ?? ev.world_x))
    && far({ x: Number(ev.lng ?? ev.world_x), y: Number(ev.lat ?? ev.world_y) }, want) < 60;
  const told = (e) => {
    try {
      const data = JSON.parse(e.reply);
      return (data.type === 'BATCH' && Array.isArray(data.events) ? data.events : [data]).some(atPlace);
    } catch { return false; }
  };
  const sent = () => {
    const e = w.link.log.find((x) => x.done >= started - 2000 && x.reply && told(x));
    return e ? e.done - started : null;
  };
  try {
    await w.untilWeb((s) => {
      if (s.mapId === a.to && seen.page === null) seen.page = Date.now() - started;
      return s.mapId === a.to && s.player && s.player.map_id === a.to && far({ x: s.player.lng, y: s.player.lat }, want) < 60;
    }, timeoutMs, 'the arrow at the new place', (ms) => { seen.readMax = Math.max(seen.readMax, ms); });
  } finally {
    t.note(`${name}: web timeline`, `app sent map ${a.to} at ${sent()} ms, page on map ${a.to} at ${seen.page} ms, arrow at ${Date.now() - started} ms, slowest page read ${seen.readMax} ms`);
  }
}

/** Plays the teleports of one recording that land on `frames` (all of them when omitted). */
export async function playArrivals(w, t, session, frames = null) {
  const rec = arrivalsOf(session);
  const list = rec.arrivals.filter((a) => !frames || frames.includes(a.frame));
  if (frames && list.length !== frames.length) throw new Error(`${session}: expected arrivals at ${frames}, found ${list.map((a) => a.frame)}`);
  for (const a of list) {
    const name = `${a.from === a.to ? `map ${a.to}` : `map ${a.from} -> ${a.to}`} (frame ${a.frame})`;
    const end = Math.min(rec.frames, a.frame + 25);
    // A few seconds of walking first, so the app knows the old place, as in play.
    await w.app.play(Math.max(1, a.mapOpen - 15), end);
    await w.app.until((s) => s.frame >= a.frame - 1, 60000, `${name}: the arrival`);
    const started = Date.now();
    const right = (s) => {
      const want = rec.at(Math.min(end, Math.max(a.frame, s.frame))) || rec.at(a.frame);
      return s.last_pos && s.last_pos.map_id === want.map && far({ x: s.last_pos.world_x, y: s.last_pos.world_y }, want) < 25;
    };
    const limit = async (what, ms, wait) => {
      try { await wait(); const took = Date.now() - started; t.note(`${name}: ${what}`, `${took} ms`); t.check(`${name}: ${what} within ${ms} ms`, took <= ms, took); } catch (e) { t.check(`${name}: ${what} within ${ms} ms`, false, e.message); }
    };
    await limit('knows the new place', 1500, () => w.app.until(right, 6000, 'the right place'));
    await limit('Mini-HUD is back', 2000, () => w.app.until((s) => s.surfaces.some((f) => f.name === 'nav_hud' && f.visible), 6000, 'the Mini-HUD'));
    await limit('web map is there', 4000, () => webArrival(w, t, name, a, rec.at(a.frame), started));
    await w.app.until((s) => s.frame >= end, 10000, 'the end of the clip');
    t.check(`${name}: the place stays right`, right(await w.app.state()), (await w.app.state()).last_pos);
  }
}
