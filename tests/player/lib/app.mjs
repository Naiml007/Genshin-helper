// Runs the real desktop app on a virtual desktop (`gh-sim play-host`): the game window shows a
// recorded session, keys go through the app's own hotkey handler, overlays render off-screen.
// Every instance has its own temp home, ports and config, so the user's app is never touched.
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createReadStream, existsSync, readFileSync } from 'node:fs';
import { cp, link, mkdir, mkdtemp, readdir, rename, rm, writeFile } from 'node:fs/promises';
import { createServer } from 'node:net';
import { availableParallelism, constants as osConstants, homedir, setPriority, tmpdir } from 'node:os';
import { delimiter, dirname, join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';

export const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const READY_TIMEOUT_MS = 60000;
const COMMAND_TIMEOUT_MS = 30000;
// Relocator indices (Teyvat + submaps) take seconds to build; the app verifies fingerprints before use.
const PLAYER_CACHE_DIR = join(process.env.LOCALAPPDATA || homedir(), 'GenshinHelperDev', 'player-cache');
const GLOBAL_INDEX_RE = /^(?:teyvat|submap)_global_index.*_v\d+\.npz$/;
let ffmpegSha256Promise = null;

function ffmpegSha256() {
  if (ffmpegSha256Promise !== null) return ffmpegSha256Promise;
  const path = PATHS.ffmpeg;
  if (!path || !existsSync(path)) { ffmpegSha256Promise = Promise.resolve(''); return ffmpegSha256Promise; }
  ffmpegSha256Promise = new Promise((resolveHash) => {
    const hash = createHash('sha256');
    const stream = createReadStream(path, { highWaterMark: 1024 * 1024 });
    stream.on('data', (chunk) => hash.update(chunk));
    stream.on('end', () => resolveHash(hash.digest('hex')));
    stream.on('error', () => resolveHash(''));
  });
  return ffmpegSha256Promise;
}

/** Where the recordings, map data and tools are; a worktree borrows them from the main checkout. */
export const PATHS = (() => {
  const git = (...args) => spawnSync('git', ['-C', ROOT, ...args], { encoding: 'utf8', windowsHide: true }).stdout || '';
  const main = (git('worktree', 'list', '--porcelain').match(/^worktree (.+)$/m) || [])[1] || ROOT;
  const pick = (...rel) => [ROOT, main].map((r) => resolve(r, ...rel)).find((p) => existsSync(p));
  const onPath = (exe) => (process.env.PATH || '').split(delimiter).map((d) => join(d, exe)).find((p) => existsSync(p));
  return {
    sessions: process.env.GH_PLAYER_SESSIONS || pick('scratch', 'qa_sessions'),
    data: process.env.GH_PLAYER_DATA || pick('data'),
    ffmpeg: process.env.GH_PLAYER_FFMPEG || onPath('ffmpeg.exe'),
    sim: process.env.GH_PLAYER_SIM, // set by run.mjs, which builds it when needed
  };
})();

const need = (name) => {
  if (!PATHS[name]) throw new Error(`tests/player: ${name} not found (see PATHS in lib/app.mjs)`);
  return PATHS[name];
};

/** Text without accents, case or spacing, because Windows OCR misreads Vietnamese accents. */
export const plain = (text) => text.normalize('NFD').replace(/[\u0300-\u036f]/g, '').replace(/đ/gi, 'd')
  .toLowerCase().replace(/[^\p{L}\p{N}]+/gu, ' ').trim();

function freePort() {
  return new Promise((res, rej) => {
    const s = createServer();
    s.on('error', rej);
    s.listen(0, '127.0.0.1', () => { const { port } = s.address(); s.close(() => res(port)); });
  });
}

export class App {
  /**
   * @param {object} o
   * @param {string} o.session  recorded session name in scratch/qa_sessions
   * @param {object} [o.config] config.json values on top of the defaults below
   * @param {string} [o.home]   reuse the home of an app that was closed with { keepHome: true }
   * @param {object} [o.env]    extra environment variables
   * @param {'auto'|'full'} [o.frames] 'full' skips .ghfc ROI cache and decodes full frames via ffmpeg
   * @param {boolean} [o.fresh] true simulates a brand-new PC (no cached indices/tiles/overlays, default config)
   */
  static async start({ session, config = {}, home = null, standby = false, env = {}, frames = 'auto', fresh = false }) {
    const app = new App();
    app.fresh = Boolean(fresh);
    app.session = join(need('sessions'), session);
    app.home = home || await mkdtemp(join(tmpdir(), 'gh-player-'));
    app.local = join(app.home, 'Local', 'GenshinHelper');
    app.roaming = join(app.home, 'Roaming', 'GenshinHelper');
    app.configPath = join(app.roaming, 'config.json');
    app.port = await freePort();
    app.lanPort = await freePort();
    const localData = join(app.local, 'data');
    if (!home) {
      await mkdir(join(app.local, 'cache'), { recursive: true });
      await mkdir(app.roaming, { recursive: true });
      if (app.fresh) {
        // Isolate read-only repo data/ into the temp home so startup update checks never write to repo data/.
        await cp(need('data'), localData, { recursive: true });
        if (Object.keys(config).length > 0) {
          await writeFile(app.configPath, JSON.stringify(config, null, 2));
        }
      } else {
        const assets = join(app.session, 'assets_cache');
        for (const d of ['tiles', 'ug_overlays']) {
          if (existsSync(join(assets, d))) await cp(join(assets, d), join(app.local, d), { recursive: true });
        }
        if (existsSync(join(assets, 'paimon_tpl.npz'))) {
          await cp(join(assets, 'paimon_tpl.npz'), join(app.local, 'cache', 'paimon_tpl.npz'));
        }
        if (existsSync(PLAYER_CACHE_DIR)) {
          for (const name of await readdir(PLAYER_CACHE_DIR)) {
            if (!GLOBAL_INDEX_RE.test(name)) continue;
            const src = join(PLAYER_CACHE_DIR, name);
            const dst = join(app.local, 'cache', name);
            try {
              await link(src, dst);
            } catch (err) {
              if (err && (err.code === 'EXDEV' || err.code === 'EPERM' || err.code === 'EACCES')) {
                await cp(src, dst);
              } else {
                throw err;
              }
            }
          }
        }
        await writeFile(app.configPath, JSON.stringify({
          language: 'vi',
          audio_enabled: true,
          audio_volume: 50,
          hoyolab_sync: { auto_check_on_startup: false, auto_update_mode: 'off' },
          ...config,
        }, null, 2));
      }
    }
    const ffSha = await ffmpegSha256();
    const args = ['play-host', '--session', app.session, '--ffmpeg', need('ffmpeg'),
      '--port', String(app.port), '--lan-port', String(app.lanPort)];
    if (standby) args.push('--standby');
    app.proc = spawn(need('sim'), args, {
      cwd: app.home,
      windowsHide: true,
      stdio: ['pipe', 'pipe', 'pipe'],
      env: {
        ...process.env,
        GH_PLAY_HOME: app.home,
        LOCALAPPDATA: join(app.home, 'Local'),
        APPDATA: join(app.home, 'Roaming'),
        GENSHIN_HELPER_DATA_DIR: app.fresh ? localData : need('data'),
        GH_HUD_OFFSCREEN: '1',
        GH_MUTE_AUDIO: '1',
        GH_NO_ELEVATE: '1',
        GH_SINGLE_INSTANCE_MUTEX: `Local\\GenshinHelper_Player_${process.pid}_${app.port}`,
        GH_LAN_BIND_HOST: '127.0.0.1',
        // Cap per-world rayon pool so N concurrent AboveNormal worlds do not spawn N*cores threads.
        ...(process.env.RAYON_NUM_THREADS ? {} : { RAYON_NUM_THREADS: String(Math.max(2, Math.min(4, Math.floor(availableParallelism() / 4)))) }),
        ...(ffSha ? { GH_SIM_FFMPEG_SHA256: ffSha } : {}),
        ...(frames === 'full' ? { GH_SIM_NO_FRAME_CACHE: '1' } : {}),
        ...env,
      },
    });
    if (process.platform === 'win32' && app.proc.pid) {
      try {
        setPriority(app.proc.pid, osConstants.priority.PRIORITY_ABOVE_NORMAL);
      } catch (err) {
        if (err && err.code !== 'ESRCH' && err.code !== 'EPERM' && err.code !== 'EACCES') {
          console.log(`[warn] setPriority(gh-sim ${app.proc.pid}): ${err.message}`);
        }
      }
    }
    app.events = [];
    app.log = [];
    app.waiters = new Set();
    app.pending = new Map();
    app.nextId = 1;
    app.closing = false;
    app.stdinBroken = false;
    app.proc.stdin.on('error', (err) => {
      app.stdinBroken = true;
      for (const [id, p] of [...app.pending]) {
        app.pending.delete(id);
        clearTimeout(p.timer);
        p.reject(new Error(`${p.cmd}: stdin closed (${err.code || err.message})`));
      }
    });
    app.exited = new Promise((r) => app.proc.on('exit', (code) => {
      app.exitCode = code;
      for (const [id, p] of [...app.pending]) {
        app.pending.delete(id);
        clearTimeout(p.timer);
        p.reject(new Error(`${p.cmd}: the app exited (${code})`));
      }
      r(code);
      app.#wake();
    }));
    createInterface({ input: app.proc.stdout }).on('line', (l) => app.#line(l));
    createInterface({ input: app.proc.stderr }).on('line', (l) => app.log.push(l));
    await app.waitEvent((e) => e.ev === 'ready', READY_TIMEOUT_MS, 'the app to start');
    return app;
  }

  #line(line) {
    if (!line.startsWith('@@')) { this.log.push(line); return; }
    const m = JSON.parse(line.slice(2));
    if (m.ev === 'reply') {
      const p = this.pending.get(m.id);
      this.pending.delete(m.id);
      if (p) { clearTimeout(p.timer); if (m.ok) p.resolve(m.result); else p.reject(new Error(`${p.cmd}: ${m.error}`)); }
      return;
    }
    m.at = Date.now();
    this.events.push(m);
    this.#wake();
  }

  #wake() { for (const w of [...this.waiters]) w(); }

  /** Position in the event list, to look only at what happens from now on. */
  mark() { return this.events.length; }

  send(cmd, args = {}, timeoutMs = COMMAND_TIMEOUT_MS) {
    return new Promise((res, rej) => {
      if (this.exitCode !== undefined) { rej(new Error(`${cmd}: the app has exited (${this.exitCode})`)); return; }
      if (this.closing && cmd !== 'quit') { rej(new Error(`${cmd}: the app is closing`)); return; }
      if (this.stdinBroken || this.proc.stdin.destroyed || !this.proc.stdin.writable) {
        rej(new Error(`${cmd}: the app stdin is closed`));
        return;
      }
      const id = this.nextId++;
      const timer = setTimeout(() => { this.pending.delete(id); rej(new Error(`${cmd} got no answer in ${timeoutMs} ms`)); }, timeoutMs);
      this.pending.set(id, { resolve: res, reject: rej, timer, cmd });
      this.proc.stdin.write(`${JSON.stringify({ id, cmd, ...args })}\n`, (err) => {
        if (!err) return;
        const p = this.pending.get(id);
        if (p) {
          this.pending.delete(id);
          clearTimeout(p.timer);
          p.reject(new Error(`${cmd}: ${err.message}`));
        }
      });
    });
  }

  /** First event from `since` on that matches; rejects with `what` when it does not come in time. */
  waitEvent(match, timeoutMs, what, since = 0) {
    return new Promise((res, rej) => {
      const look = () => {
        const hit = this.events.slice(since).find(match);
        if (hit) { done(); res(hit); return true; }
        if (this.closing || this.exitCode !== undefined) { done(); rej(new Error(`the app exited (${this.exitCode}) while waiting for ${what}\n${this.log.slice(-15).join('\n')}`)); return true; }
        return false;
      };
      const timer = setTimeout(() => { done(); rej(new Error(`no sign of ${what} within ${timeoutMs} ms`)); }, timeoutMs);
      const done = () => { clearTimeout(timer); this.waiters.delete(look); };
      if (!look()) this.waiters.add(look);
    });
  }

  state() { return this.send('state'); }

  /** Polls the app state until `pred(state)` is truthy and returns that value. */
  async until(pred, timeoutMs, what) {
    const deadline = Date.now() + timeoutMs;
    let last;
    for (;;) {
      if (this.closing || this.exitCode !== undefined) throw new Error(`the app closed while waiting for ${what}`);
      last = await this.state();
      const v = pred(last);
      if (v) return v;
      if (Date.now() > deadline) throw new Error(`no sign of ${what} within ${timeoutMs} ms; last state ${JSON.stringify({ frame: last.frame, nav: last.nav, ui: last.ui, toast: last.toast, surfaces: last.surfaces })}`);
      await new Promise((r) => setTimeout(r, 40));
    }
  }

  play(from, to, speed = 1) { return this.send('play', { from, to, speed }, 60000); }
  async switchSession(sessionName) {
    const nextPath = join(need('sessions'), sessionName);
    const res = await this.send('session', { session: nextPath }, 30000);
    this.session = nextPath;
    this.blessed = null;
    return res;
  }
  metrics() { return this.send('metrics', {}, 10000); }
  press(keys, holdMs = 60) { return this.send('press', { keys, hold_ms: holdMs }); }
  gamepad(action, opts = {}) { return this.send('gamepad', { action, ...opts }); }
  plugGamepad(kind = 'xbox', slot = 0) { return this.gamepad('plug', { kind, slot }); }
  unplugGamepad(slot = 0) { return this.gamepad('unplug', { slot }); }
  pressGamepad(combo, { slot = 0, holdMs = 60 } = {}) { return this.gamepad('press', { combo, slot, hold_ms: holdMs }); }
  mouse(x, y, action = 'move', delta = 0) { return this.send('mouse', { x, y, action, delta }); }
  desktop(changes) { return this.send('desktop', changes); }
  tray(action) { return this.send('tray', { action }); }
  screenshot(path, surface) { return this.send('screenshot', { path, surface }); }
  async read(surface, lang = 'en-US') { return (await this.send('read', { surface, lang })).text; }
  config() { return JSON.parse(readFileSync(this.configPath, 'utf8')); }

  async http(method, path, body) {
    const r = await fetch(`http://127.0.0.1:${this.port}${path}`, {
      method,
      headers: body === undefined ? {} : { 'Content-Type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(15000),
    });
    const text = await r.text();
    try { return { status: r.status, body: JSON.parse(text) }; } catch { return { status: r.status, body: text }; }
  }

  /** Playback timing summary gathered from play_done / late / roi_cache_miss events (and optional state snapshot). */
  playbackHealth(stateSnapshot = null) {
    let frames = 0;
    let lateFrames = 0;
    let maxLateMs = 0;
    let worstLateFrame = 0;
    let roiCacheMiss = false;
    let roiMissFrame = 0;
    let roiMissRect = null;
    let roiMissSeeded = false;
    const sources = new Set();
    for (const e of this.events) {
      if (e.ev === 'play_done') {
        frames += Number(e.frames || 0);
        lateFrames += Number(e.late_frames || 0);
        if (Number(e.max_late_ms || 0) > maxLateMs) {
          maxLateMs = Number(e.max_late_ms);
          worstLateFrame = Number(e.worst_late_frame || 0);
        }
        if (e.source) sources.add(e.source);
        if (e.roi_cache_miss) roiCacheMiss = true;
      } else if (e.ev === 'late') {
        const ms = Number(e.late_ms || 0);
        if (ms > maxLateMs) {
          maxLateMs = ms;
          worstLateFrame = Number(e.frame || 0);
        }
        if (lateFrames === 0) lateFrames = 1;
      } else if (e.ev === 'roi_cache_miss') {
        roiCacheMiss = true;
        if (!roiMissFrame) roiMissFrame = Number(e.frame || 0);
        if (!roiMissRect && Array.isArray(e.rect)) roiMissRect = e.rect;
        if (e.seeded) roiMissSeeded = true;
      }
    }
    const pb = stateSnapshot && stateSnapshot.playback;
    if (pb) {
      frames = Math.max(frames, Number(pb.frames || 0));
      lateFrames = Math.max(lateFrames, Number(pb.late_frames || 0));
      if (Number(pb.max_late_ms || 0) >= maxLateMs) {
        maxLateMs = Number(pb.max_late_ms || 0);
        worstLateFrame = Number(pb.worst_late_frame || worstLateFrame);
      }
      if (pb.source && pb.source !== 'none') sources.add(pb.source);
      if (pb.roi_cache_miss) {
        roiCacheMiss = true;
        if (!roiMissFrame) roiMissFrame = Number(pb.roi_miss_frame || 0);
        if (!roiMissRect && Array.isArray(pb.roi_miss_rect)) roiMissRect = pb.roi_miss_rect;
        if (pb.roi_miss_seeded) roiMissSeeded = true;
      }
    }
    const source = sources.size === 0 ? 'none' : (sources.size === 1 ? [...sources][0] : 'mixed');
    return { frames, lateFrames, maxLateMs, worstLateFrame, source, roiCacheMiss, roiMissFrame, roiMissRect, roiMissSeeded };
  }

  async close({ keepHome = false } = {}) {
    this.closing = true;
    this.#wake();
    if (this.exitCode === undefined) {
      this.send('quit').catch(() => {});
      const late = setTimeout(() => this.proc.kill(), 12000);
      await this.exited;
      clearTimeout(late);
    }
    const localCache = join(this.local, 'cache');
    if (!this.fresh && existsSync(localCache)) {
      for (const name of await readdir(localCache)) {
        if (!GLOBAL_INDEX_RE.test(name)) continue;
        const dst = join(PLAYER_CACHE_DIR, name);
        if (existsSync(dst)) continue;
        await mkdir(PLAYER_CACHE_DIR, { recursive: true });
        const tmp = join(PLAYER_CACHE_DIR, `${name}.${process.pid}.${Date.now()}.tmp`);
        try {
          await cp(join(localCache, name), tmp);
          await rename(tmp, dst);
        } catch (err) {
          await rm(tmp, { force: true });
          if (err && err.code !== 'EEXIST') console.log(`[warn] caching ${name}: ${err.message}`);
        }
      }
    }
    if (!keepHome) await rm(this.home, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
}
