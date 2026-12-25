// Runs the real desktop app on a virtual desktop (`gh-sim play-host`): the game window shows a
// recorded session, keys go through the app's own hotkey handler, overlays render off-screen.
// Every instance has its own temp home, ports and config, so the user's app is never touched.
import { spawn, spawnSync } from 'node:child_process';
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { homedir, tmpdir } from 'node:os';
import { delimiter, dirname, join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';

export const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const READY_TIMEOUT_MS = 60000;
const COMMAND_TIMEOUT_MS = 30000;
// The relocator index takes about 10 s to build; the app checks its fingerprint before using it.
const INDEX_FILE = 'teyvat_global_index_v4.npz';
const INDEX_CACHE = join(process.env.LOCALAPPDATA || homedir(), 'GenshinHelperDev', 'player-cache', INDEX_FILE);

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
   */
  static async start({ session, config = {}, home = null, standby = false, env = {} }) {
    const app = new App();
    app.session = join(need('sessions'), session);
    app.home = home || mkdtempSync(join(tmpdir(), 'gh-player-'));
    app.local = join(app.home, 'Local', 'GenshinHelper');
    app.roaming = join(app.home, 'Roaming', 'GenshinHelper');
    app.configPath = join(app.roaming, 'config.json');
    app.port = await freePort();
    app.lanPort = await freePort();
    if (!home) {
      const assets = join(app.session, 'assets_cache');
      mkdirSync(join(app.local, 'cache'), { recursive: true });
      mkdirSync(app.roaming, { recursive: true });
      for (const d of ['tiles', 'ug_overlays']) {
        if (existsSync(join(assets, d))) cpSync(join(assets, d), join(app.local, d), { recursive: true });
      }
      for (const [from, to] of [[join(assets, 'paimon_tpl.npz'), 'paimon_tpl.npz'], [INDEX_CACHE, INDEX_FILE]]) {
        if (existsSync(from)) cpSync(from, join(app.local, 'cache', to));
      }
      writeFileSync(app.configPath, JSON.stringify({
        language: 'vi',
        audio_enabled: true,
        audio_volume: 50,
        hoyolab_sync: { auto_check_on_startup: false, auto_update_mode: 'off' },
        ...config,
      }, null, 2));
    }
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
        GENSHIN_HELPER_DATA_DIR: need('data'),
        GH_HUD_OFFSCREEN: '1',
        GH_MUTE_AUDIO: '1',
        GH_NO_ELEVATE: '1',
        GH_SINGLE_INSTANCE_MUTEX: `Local\\GenshinHelper_Player_${process.pid}_${app.port}`,
        GH_LAN_BIND_HOST: '127.0.0.1',
        ...env,
      },
    });
    app.events = [];
    app.log = [];
    app.waiters = new Set();
    app.pending = new Map();
    app.nextId = 1;
    app.exited = new Promise((r) => app.proc.on('exit', (code) => { app.exitCode = code; r(code); app.#wake(); }));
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
      const id = this.nextId++;
      const timer = setTimeout(() => { this.pending.delete(id); rej(new Error(`${cmd} got no answer in ${timeoutMs} ms`)); }, timeoutMs);
      this.pending.set(id, { resolve: res, reject: rej, timer, cmd });
      this.proc.stdin.write(`${JSON.stringify({ id, cmd, ...args })}\n`);
    });
  }

  /** First event from `since` on that matches; rejects with `what` when it does not come in time. */
  waitEvent(match, timeoutMs, what, since = 0) {
    return new Promise((res, rej) => {
      const look = () => {
        const hit = this.events.slice(since).find(match);
        if (hit) { done(); res(hit); return true; }
        if (this.exitCode !== undefined) { done(); rej(new Error(`the app exited (${this.exitCode}) while waiting for ${what}\n${this.log.slice(-15).join('\n')}`)); return true; }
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
      last = await this.state();
      const v = pred(last);
      if (v) return v;
      if (Date.now() > deadline) throw new Error(`no sign of ${what} within ${timeoutMs} ms; last state ${JSON.stringify({ frame: last.frame, nav: last.nav, ui: last.ui, toast: last.toast, surfaces: last.surfaces })}`);
      await new Promise((r) => setTimeout(r, 40));
    }
  }

  play(from, to, speed = 1) { return this.send('play', { from, to, speed }); }
  press(keys, holdMs = 60) { return this.send('press', { keys, hold_ms: holdMs }); }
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

  async close({ keepHome = false } = {}) {
    if (this.exitCode === undefined) {
      this.send('quit').catch(() => {});
      const late = setTimeout(() => this.proc.kill(), 12000);
      await this.exited;
      clearTimeout(late);
    }
    const built = join(this.local, 'cache', INDEX_FILE);
    if (existsSync(built) && !existsSync(INDEX_CACHE)) {
      mkdirSync(dirname(INDEX_CACHE), { recursive: true });
      cpSync(built, INDEX_CACHE);
    }
    if (!keepHome) rmSync(this.home, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
}
