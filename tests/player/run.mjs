// Virtual player: plays the app the way a person does and checks what that person would see.
//
//   node tests/player/run.mjs                 every journey
//   node tests/player/run.mjs --only press-m,popup-settings
//   node tests/player/run.mjs --list
//   --jobs N (default: cores/6, 4 on 24 threads)   --out DIR (pictures and logs of failed journeys)   --photos (keep all)
//   --check-tools   only says whether the set can run here (exit 0 or 2), before anything is built
//
// Each file in journeys/ exports:
//   id, title       short name; one line in Vietnamese saying what the player does
//   covers          surfaces it proves end to end (scripts/check_feature_coverage.py reads them)
//   world           World.start() options: which recorded game session, app config, page...
//   run(w, t)       plays. t.check(name, ok, detail) records one thing the player would notice.
//                   t.known(name, ok, detail) is the same for a reported fault that is not fixed yet:
//                   it is printed, but does not fail the run. t.note(name, value) prints a number.
//
// Needs Windows, ffmpeg on PATH, Playwright's Chromium and the network (the web map is the real one).
// Never opens a window, plays a sound, touches the user's app, files, browser or keyboard.
// Exit codes: 0 pass, 1 fail, 2 skipped (a tool is missing).
import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { mkdir, rename, rm, writeFile } from 'node:fs/promises';
import { createServer } from 'node:net';
import { availableParallelism, constants as osConstants, cpus, homedir, setPriority, tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { monitorEventLoopDelay } from 'node:perf_hooks';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { PATHS, ROOT } from './lib/app.mjs';
import { findChrome } from './lib/cdp.mjs';
import { World } from './lib/world.mjs';

const JOURNEY_TIMEOUT_MS = 180000;
const LATE_FRAME_MS = 150;
const STARVED_EL_LAG_MS = 150;
const STARVED_CPU_PCT = 90;
const SLOW_TICK_MS = 1000;
// Seconds each journey took in the last run on this PC, so the longest start first.
const TIMES_FILE = join(process.env.LOCALAPPDATA || homedir(), 'GenshinHelperDev', 'player_times.json');
const activeRuns = new Map();
const argv = process.argv.slice(2);
const has = (f) => argv.includes(f);
const val = (f, d) => (has(f) ? argv[argv.indexOf(f) + 1] : d);

function cpuSnapshot() {
  let idle = 0;
  let total = 0;
  for (const c of cpus()) {
    const t = c.times;
    idle += t.idle;
    total += t.user + t.nice + t.sys + t.idle + t.irq;
  }
  return { idle, total };
}

function cpuBusyPct(a, b) {
  const dt = b.total - a.total;
  if (dt <= 0) return 0;
  return Math.round(Math.max(0, Math.min(100, (1 - (b.idle - a.idle) / dt) * 100)));
}

function buildSim() {
  const manifest = ['--manifest-path', join(ROOT, 'rust', 'Cargo.toml')];
  const run = (args, stdio) => spawnSync('cargo', args, { cwd: ROOT, stdio, encoding: 'utf8', windowsHide: true, maxBuffer: 1 << 28 });
  if (run(['build', '--quiet', ...manifest, '--profile', 'cv-bench', '-p', 'gh-sim'], 'inherit').status !== 0) throw new Error('gh-sim did not build');
  const meta = JSON.parse(run(['metadata', ...manifest, '--no-deps', '--format-version', '1'], ['ignore', 'pipe', 'inherit']).stdout);
  return join(meta.target_directory, 'cv-bench', 'gh-sim.exe');
}

function readTimes() {
  try { return JSON.parse(readFileSync(TIMES_FILE, 'utf8')); } catch { return {}; }
}

/** Unknown journeys first (they may be long), then the longest last time; the set ends sooner. */
function longestFirst(journeys, times) {
  const known = (j) => Number.isFinite(times[j.id]);
  return [...journeys].sort((a, b) => (known(a) - known(b)) || ((times[b.id] || 0) - (times[a.id] || 0)));
}

async function saveTimes(results) {
  const times = { ...readTimes() };
  for (const r of results) times[r.id] = Math.round((r.slotSeconds || r.seconds) * 10) / 10;
  await mkdir(dirname(TIMES_FILE), { recursive: true });
  const tmp = `${TIMES_FILE}.${process.pid}.tmp`;
  await writeFile(tmp, JSON.stringify(times, null, 1));
  await rename(tmp, TIMES_FILE).catch(() => rm(tmp, { force: true }));
}

// cores/4 saved half a minute on an idle PC, but with other work running 13 of 55 journeys needed a
// second try and the set took 680 s; with cores/6 all 55 passed at once in 277 s.
function defaultSlots() {
  return Number(process.env.GH_PLAYER_SLOTS) || Math.max(2, Math.floor(availableParallelism() / 6));
}

/**
 * One world is an app, a browser and a video decoder (~1.4 cores on average). However many runs,
 * agents and worktrees play at once, this many worlds share the machine; more only makes every one
 * of them late. A slot is a named pipe, so Windows frees it even when a run is killed.
 */
async function takeSlot() {
  const slots = defaultSlots();
  for (;;) {
    for (let i = 1; i <= slots; i++) {
      const server = createServer();
      const mine = await new Promise((r) => { server.once('error', () => r(false)); server.listen(`\\\\.\\pipe\\gh-player-slot-${i}`, () => r(true)); });
      if (mine) return () => server.close();
    }
    await new Promise((r) => setTimeout(r, 500));
  }
}

async function playJourney(j, outDir) {
  const free = await takeSlot();
  try {
    const r = await playInSlot(j, outDir);
    if (r.timing && r.timing.roiCacheMiss && j.world?.frames !== 'full') {
      const miss = {
        frame: r.timing.roiMissFrame,
        rect: r.timing.roiMissRect,
        seeded: Boolean(r.timing.roiMissSeeded),
      };
      console.log(`[ROI MISS] ${j.id} missed .ghfc at frame ${miss.frame} rect ${JSON.stringify(miss.rect)}${miss.seeded ? ' (seeded)' : ''} — replaying from real frames (ffmpeg)`);
      await rm(r.dir, { recursive: true, force: true }).catch(() => {});
      const full = await playInSlot(j, outDir, { frames: 'full' });
      full.roiMissReplay = miss;
      full.slotSeconds = r.seconds + full.seconds;
      return full;
    }
    return r;
  } finally { free(); }
}

async function playInSlot(j, outDir, worldOverrides = {}) {
  const peerSet = new Set();
  for (const [peerId, otherSet] of activeRuns) {
    peerSet.add(peerId);
    otherSet.add(j.id);
  }
  activeRuns.set(j.id, peerSet);
  const started = Date.now();
  const cpu0 = cpuSnapshot();
  const el = monitorEventLoopDelay({ resolution: 20 });
  el.enable();
  const checks = [];
  const notes = [];
  const dir = join(outDir, j.id);
  await mkdir(dir, { recursive: true });
  let world = null;
  const t = {
    dir,
    check(name, ok, detail) { checks.push({ name, ok: Boolean(ok), detail }); return Boolean(ok); },
    known(name, ok, detail) { checks.push({ name, ok: true, known: ok ? 'fixed?' : 'known fault', detail }); },
    note(name, value) { notes.push(`${name} ${value}`); },
    photo: (name) => world && world.photograph(dir, name),
  };
  const abortOnRoiMiss = j.world?.frames !== 'full' && worldOverrides.frames !== 'full';
  let roiMissAborted = false;
  let error = null;
  let timer;
  let removeMissWaiter = null;
  const phase = { start: 0, run: 0, close: 0 };
  try {
    await Promise.race([
      (async () => {
        world = await World.start({ ...j.world, ...worldOverrides });
        phase.start = Date.now() - started;
        if (abortOnRoiMiss) {
          let onMiss;
          const missP = new Promise((resolve) => {
            onMiss = () => {
              if (world.app.events.some((e) => e.ev === 'roi_cache_miss')) {
                roiMissAborted = true;
                resolve();
              }
            };
          });
          world.app.waiters.add(onMiss);
          removeMissWaiter = () => world.app.waiters.delete(onMiss);
          onMiss();
          const runP = j.run(world, t);
          // Avoid unhandled rejection if the journey aborts mid-run after ROI cache miss.
          runP.catch(() => {});
          await Promise.race([runP, missP]);
        } else {
          await j.run(world, t);
        }
      })(),
      new Promise((_, rej) => { timer = setTimeout(() => rej(new Error(`journey took longer than ${JOURNEY_TIMEOUT_MS / 1000} s`)), JOURNEY_TIMEOUT_MS); }),
    ]);
  } catch (e) { error = e; }
  phase.run = Date.now() - started - phase.start;
  if (removeMissWaiter) removeMissWaiter();
  clearTimeout(timer);
  el.disable();
  const cpuPct = cpuBusyPct(cpu0, cpuSnapshot());
  const rawElMaxMs = Number.isFinite(el.max) && el.max < 1e12 ? Math.round(el.max / 1e6) : 0;
  let stateSnap = null;
  if (world && world.app && world.app.exitCode === undefined) {
    stateSnap = await world.app.send('state', {}, 3000).catch(() => null);
  }
  const playback = world && world.app
    ? world.app.playbackHealth(stateSnap)
    : { frames: 0, lateFrames: 0, maxLateMs: 0, worstLateFrame: 0, source: 'none', roiCacheMiss: false, roiMissFrame: 0, roiMissRect: null, roiMissSeeded: false };
  const timing = { ...playback, cpuPct, eventLoopMaxMs: rawElMaxMs, maxTickMs: Number(stateSnap?.tracking_perf?.max_tick_ms || 0) };
  const ok = !roiMissAborted && !error && checks.length > 0 && checks.every((c) => c.ok);
  if (world && !ok && !roiMissAborted) {
    await t.photo('at_failure');
    await writeFile(join(dir, 'app.log'), world.app ? world.app.log.join('\n') : '');
    await writeFile(join(dir, 'events.json'), JSON.stringify({ timing, app: world.app && world.app.events, web: world.link && world.link.log }, null, 1));
  }
  const closing = Date.now();
  if (world) await world.close().catch((e) => { error ||= e; });
  phase.close = Date.now() - closing;
  activeRuns.delete(j.id);
  if (ok && !has('--photos')) await rm(dir, { recursive: true, force: true });
  return { id: j.id, title: j.title, ok: ok && !error, checks, notes, timing, phase, peers: [...peerSet], error, seconds: (Date.now() - started) / 1000, dir };
}

function report(r, note = '') {
  const lines = [`[${r.ok ? 'PASS' : 'FAIL'}] ${r.id} (${r.seconds.toFixed(1)} s, ${r.checks.length} checks)${note} ${r.title}`];
  for (const c of r.checks) if (!c.ok) lines.push(`    [FAIL] ${c.name}  -> ${JSON.stringify(c.detail)}`);
  for (const c of r.checks) if (c.known) lines.push(`    [${c.known.toUpperCase()}] ${c.name}  -> ${JSON.stringify(c.detail)}`);
  for (const n of r.notes) lines.push(`    ${n}`);
  if (r.roiMissReplay) {
    const m = r.roiMissReplay;
    lines.push(`    [ROI MISS -> FULL FRAMES] .ghfc missed at frame ${m.frame} rect ${JSON.stringify(m.rect)}${m.seeded ? ' (seeded)' : ''}; replayed from real frames (ffmpeg) and counted only this result`);
  }
  const tm = r.timing;
  const peersText = r.peers && r.peers.length ? `other worlds: ${r.peers.join(', ')}` : 'alone';
  const showPeers = Boolean(!r.ok || note || (tm && (tm.lateFrames > 0 || tm.eventLoopMaxMs > STARVED_EL_LAG_MS)));
  if (tm) {
    if (tm.lateFrames > 0) {
      lines.push(`    [LATE] recording slipped: ${tm.lateFrames}/${tm.frames} frame(s) >${LATE_FRAME_MS} ms late (max ${tm.maxLateMs} ms at frame ${tm.worstLateFrame}, source ${tm.source}, host CPU ${tm.cpuPct}%, node lag ${tm.eventLoopMaxMs} ms, ${peersText})`);
    } else if (tm.eventLoopMaxMs > STARVED_EL_LAG_MS || (!r.ok && tm.cpuPct >= STARVED_CPU_PCT)) {
      lines.push(`    [BUSY] host was busy/starved (host CPU ${tm.cpuPct}%, node lag ${tm.eventLoopMaxMs} ms, max frame late ${tm.maxLateMs} ms, source ${tm.source}, ${peersText})`);
    } else if (!r.ok) {
      lines.push(`    [TIMING OK] recording on time (max frame late ${tm.maxLateMs} ms, source ${tm.source}, host CPU ${tm.cpuPct}%, node lag ${tm.eventLoopMaxMs} ms, ${peersText})`);
    } else if (showPeers) {
      lines.push(`    [RETRY CONTEXT] host CPU ${tm.cpuPct}%, node lag ${tm.eventLoopMaxMs} ms, max frame late ${tm.maxLateMs} ms, source ${tm.source}, ${peersText}`);
    }
    // A player would feel this as a frozen arrow or HUD, even when no check looked at that moment.
    if (tm.maxTickMs > SLOW_TICK_MS) lines.push(`    [SLOW TICK] one tracking-loop tick took ${tm.maxTickMs} ms (host CPU ${tm.cpuPct}%, max frame late ${tm.maxLateMs} ms)`);
  }
  if (r.error) lines.push(`    [ERROR] ${r.error.message}`);
  if (!r.ok) lines.push(`    pictures and logs: ${r.dir}`);
  console.log(lines.join('\n'));
}

async function main() {
  if (process.platform === 'win32') {
    try {
      setPriority(process.pid, osConstants.priority.PRIORITY_ABOVE_NORMAL);
    } catch (err) {
      if (err && err.code !== 'EPERM' && err.code !== 'EACCES') {
        console.log(`[warn] setPriority(node): ${err.message}`);
      }
    }
  }
  const dir = join(dirname(fileURLToPath(import.meta.url)), 'journeys');
  let journeys = await Promise.all(readdirSync(dir).filter((f) => f.endsWith('.mjs')).sort()
    .map((f) => import(pathToFileURL(join(dir, f)).href)));
  if (has('--list')) { for (const j of journeys) console.log(`${j.id.padEnd(26)} ${j.title}`); return 0; }
  const only = val('--only', '').split(',').filter(Boolean);
  if (only.length) {
    const unknown = only.filter((id) => !journeys.some((j) => j.id === id));
    if (unknown.length) throw new Error(`no such journey: ${unknown.join(', ')}`);
    journeys = journeys.filter((j) => only.includes(j.id));
  }
  const present = (p) => Boolean(p) && existsSync(p);
  const missing = [[process.platform === 'win32', 'Windows'], [findChrome(), 'Playwright Chromium'], [present(PATHS.ffmpeg), 'ffmpeg on PATH'],
    [present(PATHS.sessions), 'recorded sessions (scratch/qa_sessions)'], [present(PATHS.data), 'map data (data/)']].filter(([ok]) => !ok);
  if (missing.length) { console.log(`[SKIP] missing: ${missing.map(([, n]) => n).join(', ')}`); return 2; }
  if (has('--check-tools')) return 0;
  PATHS.sim ||= buildSim();

  const outDir = val('--out') || mkdtempSync(join(tmpdir(), 'gh-player-out-'));
  const started = Date.now();
  const queue = longestFirst(journeys, readTimes());
  const results = [];
  const jobs = Math.min(Number(val('--jobs', defaultSlots())), queue.length);
  await Promise.all(Array.from({ length: jobs }, async (_, workerIdx) => {
    // Spread out the initial Chromium + app startup burst so N worlds do not hit disk/CPU at t=0.
    if (workerIdx > 0) await new Promise((r) => setTimeout(r, workerIdx * 500));
    while (queue.length) {
      const r = await playJourney(queue.shift(), outDir);
      results.push(r);
      report(r);
    }
  }));
  // Several apps and browsers at once can starve one of them; a real fault also fails alone.
  for (const [i, r] of results.entries()) {
    if (r.ok || journeys.length === 1) continue;
    const again = await playJourney(journeys.find((j) => j.id === r.id), join(outDir, 'alone'));
    results[i] = again;
    report(again, again.ok ? ' [WARN: failed once while others ran]' : ' [played again alone]');
  }
  await saveTimes(results);
  // The longest journeys bound the wall time: show where their seconds go.
  const longest = [...results].sort((a, b) => b.seconds - a.seconds).slice(0, 5)
    .map((r) => `${r.id} ${r.seconds.toFixed(1)} s (start ${(r.phase.start / 1000).toFixed(1)}, play ${(r.phase.run / 1000).toFixed(1)}, close ${(r.phase.close / 1000).toFixed(1)})`);
  console.log(`Longest: ${longest.join('; ')}`);
  const failed = results.filter((r) => !r.ok);
  const checks = results.reduce((n, r) => n + r.checks.length, 0);
  if (failed.length) {
    for (const r of failed) {
      const reasons = r.checks.filter((c) => !c.ok).map((c) => c.name);
      if (r.error) reasons.push(`error: ${r.error.message}`);
      console.log(`  [FAILED] ${r.id}: ${reasons.join('; ') || 'no checks recorded'}`);
    }
  }
  console.log(`${failed.length ? `FAILED ${failed.length}/${results.length} journeys` : `ALL ${results.length} JOURNEYS PASSED`} (${checks} checks, ${((Date.now() - started) / 1000).toFixed(0)} s)`);
  if (!failed.length && !has('--photos') && !has('--out')) rmSync(outDir, { recursive: true, force: true });
  return failed.length ? 1 : 0;
}

main().then((code) => process.exit(code), (e) => { console.error(`[ERROR] ${e.stack}`); process.exit(1); });
