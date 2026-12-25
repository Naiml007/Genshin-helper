import { existsSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { arrivalsOf } from '../lib/arrivals.mjs';

export const id = 'first-install';
export const title = 'Cài mới (chưa có cache index/tile, cấu hình mặc định): đi bộ, dịch chuyển vào hang và sang bản đồ phụ mượt, phím tắt <300 ms, không tick nào >1 s';
export const covers = ['play:walk', 'play:teleport', 'play:submap', 'play:cave'];
export const world = { session: 'sess_20261127_011306', mapId: 2, fresh: true, frames: 'full' };

const HOTKEY_MAX_MS = 300;
const TICK_MAX_MS = 1000;
const far = (a, b) => Math.hypot(a.x - b.x, a.y - b.y);

function listDir(p) {
  return existsSync(p) ? readdirSync(p) : [];
}

/** Measures round-trip latency of Alt+X off and back on (swallow + sound feedback). */
async function probeHotkey(app, t, label) {
  let worst = 0;
  let allSwallowed = true;
  for (let i = 0; i < 2; i++) {
    const since = app.mark();
    const t0 = Date.now();
    const key = await app.press('alt+x', 20);
    await app.waitEvent((e) => e.ev === 'sound', 3000, `Alt+X feedback (${label})`, since);
    const ms = Date.now() - t0;
    if (ms > worst) worst = ms;
    if (!key.swallowed || !key.up_swallowed) allSwallowed = false;
  }
  t.note(`hotkey ${label}`, `${worst} ms`);
  t.check(`hotkey answers within ${HOTKEY_MAX_MS} ms (${label})`, allSwallowed && worst <= HOTKEY_MAX_MS, { worst, allSwallowed });
  return worst;
}

export async function run(w, t) {
  const { app } = w;
  const rec = arrivalsOf(world.session);
  const startTiles = listDir(join(app.local, 'tiles'));
  const startUg = listDir(join(app.local, 'ug_overlays'));
  t.check('starts with no pre-cached tiles or underground overlays',
    startTiles.length === 0 && startUg.length === 0, { startTiles, startUg });

  // 1. Cold walk on Teyvat (no cached Teyvat index, region classifier, Paimon template or tiles).
  await app.play(200, 290);
  await probeHotkey(app, t, 'during cold index warmup');
  const walkStarted = Date.now();
  const walkRight = (s) => {
    const want = rec.at(Math.min(290, Math.max(200, s.frame))) || rec.at(250);
    return s.last_pos && s.last_pos.map_id === 2 && far({ x: s.last_pos.world_x, y: s.last_pos.world_y }, want) < 25;
  };
  try {
    await app.until(walkRight, 15000, 'cold Teyvat lock');
    const lockMs = Date.now() - walkStarted;
    t.note('cold walk lock', `${lockMs} ms`);
    t.check('cold walk locks on Teyvat within 12000 ms', lockMs <= 12000, lockMs);
  } catch (e) {
    t.check('cold walk locks on Teyvat within 12000 ms', false, e.message);
  }
  const hudWalk = await app.until((s) => s.surfaces.some((f) => f.name === 'nav_hud' && f.visible), 4000, 'Mini-HUD during walk').catch(() => false);
  t.check('Mini-HUD appears during cold walk', Boolean(hudWalk));
  const webWalk = await w.untilWeb((s) => s.mapId === 2 && s.player && s.player.map_id === 2
    && far({ x: s.player.lng, y: s.player.lat }, rec.at(250)) < 80, 6000, 'web map arrow during cold walk').catch(() => null);
  t.check('web map follows during cold walk', Boolean(webWalk), webWalk && webWalk.player);
  await probeHotkey(app, t, 'while walking');

  // 2. Teleport into a cave (frame 510, map 2 underground) and then to a sub-map (frame 1003, map 7).
  for (const targetFrame of [510, 1003]) {
    const a = rec.arrivals.find((x) => x.frame === targetFrame);
    if (!a) throw new Error(`missing arrival ${targetFrame}`);
    const tag = a.to === 2 ? `cave map 2 (frame ${a.frame})` : `sub-map ${a.from} -> ${a.to} (frame ${a.frame})`;
    const end = Math.min(rec.frames, a.frame + 25);
    await app.play(Math.max(1, a.mapOpen - 15), end);
    await app.until((s) => s.frame >= a.frame - 1, 60000, `${tag}: arrival frame`);
    const started = Date.now();
    const right = (s) => {
      const want = rec.at(Math.min(end, Math.max(a.frame, s.frame))) || rec.at(a.frame);
      return s.last_pos && s.last_pos.map_id === want.map && far({ x: s.last_pos.world_x, y: s.last_pos.world_y }, want) < 25;
    };
    const limit = async (what, ms, wait) => {
      try {
        await wait();
        const took = Date.now() - started;
        t.note(`${tag}: ${what}`, `${took} ms`);
        t.check(`${tag}: ${what} within ${ms} ms`, took <= ms, took);
      } catch (e) {
        t.check(`${tag}: ${what} within ${ms} ms`, false, e.message);
      }
    };
    await limit('knows the new place', 1500, () => app.until(right, 6000, 'the right place'));
    await limit('Mini-HUD is back', 2000, () => app.until((s) => s.surfaces.some((f) => f.name === 'nav_hud' && f.visible), 6000, 'Mini-HUD'));
    await limit('web map is there', 4000, () => w.untilWeb((s) => s.mapId === a.to && s.player && s.player.map_id === a.to
      && far({ x: s.player.lng, y: s.player.lat }, rec.at(a.frame)) < 60, 8000, 'arrow at new place'));
    await probeHotkey(app, t, `after ${tag}`);
    await app.until((s) => s.frame >= end, 10000, 'end of clip');
    const stEnd = await app.state();
    t.check(`${tag}: position stays right`, right(stEnd), stEnd.last_pos);
    if (a.to === 2) {
      t.check(`${tag}: detects underground cave`, Boolean(stEnd.last_pos && stEnd.last_pos.is_underground), stEnd.last_pos);
    }
  }

  // 3. No tracking loop tick took longer than 1 s (read from AppState tracking_perf and app log).
  const finalState = await app.state();
  const perf = finalState.tracking_perf || {};
  const loopLines = app.log.filter((l) => l.includes('[Loop] minimap'));
  const maxLogP90 = loopLines.reduce((best, line) => {
    const m = line.match(/p90\s+([0-9.]+)\s*ms/);
    return m ? Math.max(best, Number(m[1])) : best;
  }, 0);
  const maxTickMs = Number(perf.max_tick_ms || 0);
  t.note('tracking_perf max_tick_ms', `${maxTickMs} ms (ticks=${perf.tick_count || 0}, >50ms=${perf.slow_tick_count_gt50ms || 0}, log p90 max=${maxLogP90} ms)`);
  t.note('built cache files', listDir(join(app.local, 'cache')).join(', ') || '(none)');
  t.check(`no tracking loop tick took longer than ${TICK_MAX_MS} ms`,
    perf.tick_count > 0 && maxTickMs <= TICK_MAX_MS && maxLogP90 <= TICK_MAX_MS,
    { perf, maxLogP90, loopLines });
}
