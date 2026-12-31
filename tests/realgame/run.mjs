// Tests the app on the real game while BetterGI plays it in its own Windows session. See README.md.
//   node tests/realgame/run.mjs [--seconds 300] [--exe <GenshinHelper.exe>] [--no-fps] [--rescore <run folder>]
import { spawn, spawnSync } from 'node:child_process';
import { closeSync, cpSync, existsSync, fstatSync, mkdirSync, openSync, readFileSync, readSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { request } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { loadConversion, passedSpots, readBetterGi, score } from './score.mjs';

const HERE = fileURLToPath(new URL('.', import.meta.url)), ROOT = join(HERE, '..', '..'), PORT = 18765;
const arg = (name, fallback) => { const i = process.argv.indexOf(`--${name}`); return i < 0 ? fallback : process.argv[i + 1] ?? true; };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const stop = (why) => { console.log(`[realgame] SKIPPED: ${why}`); process.exit(3); };
const dayStart = () => new Date().setHours(0, 0, 0, 0);
const SAVED = join(process.env.LOCALAPPDATA, 'GenshinHelperDev', 'realgame');

function report(run) {
  const { poses, log, day, fps, routes, used } = run, { arrivals } = readBetterGi(log, day);
  const { checks, median, off } = score(poses, arrivals.filter((a) => a.at >= run.from && a.at <= run.to), loadConversion());
  if (used) checks.push(['the app stays up', !used.includes('CRASHED'), used]);
  if (fps?.length === 2) checks.push(['the game keeps its FPS', fps[1].fps >= fps[0].fps * 0.95, `${fps[0].fps} without the app, ${fps[1].fps} with it (1% low ${fps[0].low_1pct} and ${fps[1].low_1pct})`]);
  const reached = (routes || []).flatMap((r) => passedSpots(r, arrivals).map((s) => ({ ...s, file: r.file })));
  if (reached.length) checks.push(['farm spots BetterGI reached are passed by themselves', reached.filter((s) => s.passed).length >= reached.length * 0.8, `${reached.filter((s) => s.passed).length} of ${reached.length} on ${new Set(reached.map((s) => s.file)).size} route(s)`]);
  for (const [what, ok, got] of checks) console.log(`${ok ? '[OK]  ' : '[FAIL]'} ${what}: ${got}`);
  console.log(`closest to the point: ${median} m (median of ${off.length} arrivals)`);
  return checks.every((c) => c[1]);
}

const old = arg('rescore');
if (old) process.exit(report(JSON.parse(readFileSync(join(old, 'run.json'), 'utf8'))) ? 0 : 1);

// BetterGI's log says which Windows session it plays in. Only a session of its own is used: never the user's screen.
const bgi = ['C:\\Program Files\\BetterGI', 'D:\\BetterGI'].find((d) => existsSync(join(d, 'BetterGI.exe'))) ?? stop('BetterGI is not installed');
const logs = join(bgi, 'log'), logFile = join(logs, readdirSync(logs).filter((f) => /^better-genshin-impact\d+\.log$/.test(f)).sort().at(-1));
const read = (from) => { const fd = openSync(logFile, 'r'); try { const n = fstatSync(fd).size - from, b = Buffer.alloc(Math.max(0, n)); readSync(fd, b, 0, b.length, from); return b; } finally { closeSync(fd); } };
const size = () => { const fd = openSync(logFile, 'r'); try { return fstatSync(fd).size; } finally { closeSync(fd); } };
const tail = read(Math.max(0, size() - 200000)).toString('utf8'), child = [...tail.matchAll(/ChildSession:S(\d+):/g)].at(-1);
const lastTime = [...tail.matchAll(/^\[(\d+):(\d+):(\d+)/gm)].at(-1), idle = (Date.now() - dayStart()) / 1000 - (+lastTime[1] * 3600 + +lastTime[2] * 60 + +lastTime[3]);
if (!child || Math.abs(idle) > 120) stop('BetterGI is not playing in a session of its own right now');

const seconds = Number(arg('seconds', 300)), exe = arg('exe', join(ROOT, 'dist', 'GenshinHelper', 'GenshinHelper.exe'));
const sim = process.env.GH_PLAYER_SIM || (spawnSync('cargo', ['metadata', '--no-deps', '--format-version', '1', '--manifest-path', join(ROOT, 'rust', 'Cargo.toml')], { encoding: 'utf8', windowsHide: true }).stdout.match(/"target_directory":"([^"]+)"/)[1].replaceAll('\\\\', '\\') + '\\cv-bench\\gh-sim.exe');
const work = join(tmpdir(), `gh-realgame-${process.pid}`), home = join(work, 'home'), local = join(home, 'Local', 'GenshinHelper'), roaming = join(home, 'Roaming', 'GenshinHelper');
const inSession = (name, file, args, wait) => new Promise((done) => {
  let out = ''; const p = spawn('powershell.exe', ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', join(HERE, 'in_session.ps1'), '-Session', child[1], '-Exe', file, '-Arguments', args,
    '-Out', join(work, `${name}.txt`), '-Wait', String(wait), '-Name', `GH_realgame_${name}`], { windowsHide: true });
  p.stdout.on('data', (d) => { out += d; }); p.on('exit', () => done(out.replaceAll('\0', '')));
});
const measureFps = async () => { const line = (await inSession('fps', sim, 'game-fps --seconds 20', 45)).match(/\{.*"fps".*\}/); return line && JSON.parse(line[0]); };
// node:http, not fetch: fetch adds a browser's Sec-Fetch headers, and the app refuses changes from web pages.
const api = (path, body) => new Promise((done) => {
  const q = request({ host: '127.0.0.1', port: PORT, path, method: body ? 'POST' : 'GET', timeout: 3000, headers: body ? { 'content-type': 'application/json' } : {} }, (r) => {
    const parts = []; r.on('data', (d) => parts.push(d)); r.on('end', () => { try { done(JSON.parse(Buffer.concat(parts))); } catch { done(null); } });
  });
  q.on('timeout', () => q.destroy()); q.on('error', () => done(null)); q.end(body && JSON.stringify(body));
});
const files = new Map(), scripts = join(bgi, 'User', 'JsScript');
for (const f of readdirSync(scripts, { recursive: true })) if (f.endsWith('.json') && f.includes('pathing')) files.set(f.split(/[\\/]/).at(-1), join(scripts, f));

const run = { exe, day: dayStart(), poses: [], routes: [], fps: [] };
let appDone;
try {
  // The app gets copies of the user's map data and its own settings, so the user's app and routes are never touched.
  mkdirSync(roaming, { recursive: true });
  for (const d of ['data', 'cache', 'tiles', 'ug_overlays']) { const src = join(process.env.LOCALAPPDATA, 'GenshinHelper', d); if (existsSync(src)) cpSync(src, join(local, d), { recursive: true }); }
  writeFileSync(join(roaming, 'config.json'), JSON.stringify({ language: 'vi', audio_enabled: false, minimap_tracking: true, radar_enabled: true, hoyolab_sync: { auto_check_on_startup: false, auto_update_mode: 'off' } }));
  const wantFps = !process.argv.includes('--no-fps') && existsSync(sim), first = wantFps ? await measureFps() : null;
  if (first) run.fps.push(first);

  appDone = inSession('app', join(HERE, 'app.ps1'), `-App '${exe}' -HomeDir '${home}' -Port ${PORT} -Secs ${seconds + 60}`, seconds + 90);
  const started = Date.now(); while (!await api('/status')) { if (Date.now() - started > 60000) throw new Error('the app did not start beside the game'); await sleep(200); }
  let seen = size(), seq = 0, open = null, lastCheck = 0; const logFrom = seen, end = Date.now() + seconds * 1000; run.from = Date.now();
  // Follow in the app the very route BetterGI is running, from the middle too.
  const follow = async (file) => {
    if (open) open.to = Date.now();
    open = null;
    if (!files.has(file)) return;
    const raw = JSON.parse(readFileSync(files.get(file), 'utf8').replace(/^\uFEFF/, '')), answer = await api('/route', { action: 'import', raw });
    if (!answer || answer.ok === false || answer.error) throw new Error(`the app refused ${file}: ${JSON.stringify(answer)}`);
    open = { file, from: Date.now(), positions: raw.positions.map((p, i) => ({ id: String(p.id ?? i), x: p.x, y: p.y })), stops: {} }; run.routes.push(open);
  };
  const running = readBetterGi(tail, run.day).routes.at(-1) ?? readBetterGi(read(Math.max(0, seen - 3000000)).toString('utf8'), run.day).routes.at(-1);
  if (running) await follow(running.file);
  const second = first && sleep(5000).then(measureFps);
  while (Date.now() < end) {
    const e = await api(`/poll?since=${seq}`); seq = Math.max(seq, e?._seq || 0);
    if (e?.type === 'MINIMAP_POSITION' && Number.isFinite(e.lat)) run.poses.push({ at: Date.now(), map_id: e.map_id, lat: e.lat, lng: e.lng, floor: e.floor_short });
    if (Date.now() - lastCheck > 1000) {
      lastCheck = Date.now();
      const now = size(); let news = '';
      if (now > seen) { news = read(seen).toString('utf8'); seen = now; }
      if (open) for (const s of (await api('/route', { action: 'status' }))?.active_stops || []) open.stops[s.id.split(':').at(-1)] = { kind: s.kind, passed: s.collected };
      const next = readBetterGi(news, run.day).routes.at(-1);
      if (next) await follow(next.file);
    }
    await sleep(40);
  }
  run.to = Date.now(); run.log = read(logFrom).toString('utf8');
  const with_ = await second; if (with_) run.fps.push(with_);
} finally {
  if (existsSync(home)) writeFileSync(join(home, 'stop'), '');
  run.used = (await appDone)?.match(/(USED|CRASHED).*/)?.[0];
  // A file still held for a moment must not cost the run its result.
  try { rmSync(work, { recursive: true, force: true, maxRetries: 10, retryDelay: 500 }); } catch (err) { console.log(`[warn] left behind: ${work} (${err.code})`); }
}
const folder = join(SAVED, new Date().toISOString().slice(0, 19).replaceAll(':', '-')); mkdirSync(folder, { recursive: true });
writeFileSync(join(folder, 'run.json'), JSON.stringify(run));
const good = report(run);
console.log(`${good ? 'REAL GAME PASS' : 'REAL GAME FAIL'}  (kept in ${folder})`);
process.exit(good ? 0 : 1);
