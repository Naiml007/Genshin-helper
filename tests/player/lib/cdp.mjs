// Shared Chromium / CDP helpers for the virtual-player tests (Node >= 22, no npm dependencies).
//
// launchChromium() starts a headless Chromium with a throwaway profile and the unpacked extension.
// Everything runs over one browser WebSocket; pages and the extension worker are flattened sessions.
import { spawn, spawnSync } from 'node:child_process';
import { existsSync, readdirSync, rmSync } from 'node:fs';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { constants as osConstants, setPriority, tmpdir } from 'node:os';
import { join } from 'node:path';

export const EXT_ID = 'nfkijdoblmphmdljfogooajhbldkeojh';
export const APP_ORIGIN = 'http://127.0.0.1:8765';
// Pass in `extraArgs` when the desktop app is mocked: Chromium then cannot reach a GenshinHelper
// that is really running, not even in the moment before the mock is attached to the worker.
export const BLOCK_REAL_APP = '--host-resolver-rules=MAP 127.0.0.1:8765 ~NOTFOUND';
const CDP_CALL_TIMEOUT_MS = 20000;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// GH_CHROME, else the newest Playwright Chromium; null when there is none.
export function findChrome() {
  if (process.env.GH_CHROME && existsSync(process.env.GH_CHROME)) return process.env.GH_CHROME;
  const base = join(process.env.LOCALAPPDATA || '', 'ms-playwright');
  if (!existsSync(base)) return null;
  const dirs = readdirSync(base).filter((d) => /^chromium-\d+$/.test(d))
    .sort((a, b) => Number(b.split('-')[1]) - Number(a.split('-')[1]));
  for (const d of dirs) {
    for (const sub of ['chrome-win64', 'chrome-win']) {
      const exe = join(base, d, sub, 'chrome.exe');
      if (existsSync(exe)) return exe;
    }
  }
  return null;
}

// Runs `pred` until it returns something truthy; a throwing `pred` counts as "not yet" (the page may
// be navigating). Returns the last value, so a timeout gives a falsy result instead of an exception.
export async function waitUntil(pred, timeoutMs = 15000, intervalMs = 100) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    let value = null;
    try { value = await pred(); } catch (e) {}
    if (value || Date.now() >= deadline) return value;
    await sleep(intervalMs);
  }
}

// One WebSocket. The object itself talks to the browser target; session(id) gives the same API for a
// session attached with { flatten: true }.
export class Cdp {
  constructor(wsUrl) {
    this.sessionId = undefined;
    this.ws = new WebSocket(wsUrl);
    this.lastId = { value: 0 };
    this.pending = new Map();
    this.handlers = new Set();
    this.ws.onmessage = (ev) => {
      const m = JSON.parse(ev.data);
      const p = m.id && this.pending.get(m.id);
      if (p) {
        this.pending.delete(m.id);
        clearTimeout(p.timer);
        if (m.error) p.reject(new Error(`CDP ${p.method}: ${m.error.message}`));
        else p.resolve(m.result);
      } else if (m.method) {
        for (const h of [...this.handlers]) if (h.sessionId === m.sessionId) h.fn(m.method, m.params || {});
      }
    };
    this.ws.onclose = () => {
      for (const p of this.pending.values()) { clearTimeout(p.timer); p.reject(new Error(`CDP ${p.method}: socket closed`)); }
      this.pending.clear();
    };
    this.ready = new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('CDP socket did not open')), CDP_CALL_TIMEOUT_MS);
      this.ws.onopen = () => { clearTimeout(timer); resolve(); };
      this.ws.onerror = () => { clearTimeout(timer); reject(new Error('CDP socket error')); };
    });
  }

  session(sessionId) {
    return Object.assign(Object.create(this), { sessionId });
  }

  // Resolves with the CDP `result`; rejects on a CDP error, a timeout or a closed socket.
  send(method, params = {}, timeoutMs = CDP_CALL_TIMEOUT_MS) {
    return new Promise((resolve, reject) => {
      const id = ++this.lastId.value;
      const timer = setTimeout(() => {
        if (this.pending.delete(id)) reject(new Error(`CDP ${method} timed out after ${timeoutMs} ms`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer, method });
      try {
        this.ws.send(JSON.stringify({ id, method, params, sessionId: this.sessionId }));
      } catch (e) {
        this.pending.delete(id);
        clearTimeout(timer);
        reject(e);
      }
    });
  }

  // fn(method, params) for every event of this session; returns a function that removes it.
  on(fn) {
    const entry = { sessionId: this.sessionId, fn };
    this.handlers.add(entry);
    return () => this.handlers.delete(entry);
  }

  // Evaluates an expression (promises are awaited) and returns its JSON value; page errors throw.
  async eval(expression, timeoutMs) {
    const r = await this.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true }, timeoutMs);
    if (r.exceptionDetails) {
      const { exception, text } = r.exceptionDetails;
      throw new Error((exception && exception.description) || text);
    }
    return r.result.value;
  }

  close() { try { this.ws.close(); } catch (e) {} }
}

// Answers a paused Fetch request with JSON (or with a bare status when `body` is undefined).
export function fulfillJson(session, requestId, body, { status = 200, headers = {} } = {}) {
  return session.send('Fetch.fulfillRequest', {
    requestId,
    responseCode: status,
    responseHeaders: Object.entries({ 'Content-Type': 'application/json', 'Access-Control-Allow-Origin': '*', ...headers })
      .map(([name, value]) => ({ name, value })),
    body: body === undefined ? '' : Buffer.from(JSON.stringify(body)).toString('base64'),
  }).catch(() => {}); // the page or worker went away: nobody is waiting for the answer
}

// Starts a private headless Chromium with the unpacked extension. Returns
//   { browser, page, worker(), newPage(), profile, close() }
// `page` is an about:blank tab: install interceptions on it, then send Page.navigate.
// `onWorker(session)` runs for every start of the extension's service worker, before a restarted
// worker executes any code. Chromium stops idle MV3 workers at will, so interceptions of the worker's
// requests belong there; worker() returns the session of the worker running now (or null).
// close() kills only this browser and deletes its profile; it also runs when Node exits.
export async function launchChromium({ extDir, lang = 'en-US', windowSize = [1920, 1080], extraArgs = [], onWorker = null, reducedMotion = true }) {
  const chrome = findChrome();
  if (!chrome) throw new Error('no Chromium found (set GH_CHROME or install Playwright Chromium)');
  const profile = await mkdtemp(join(tmpdir(), 'gh_player_'));
  // Desktop-sized window: at the small headless default HoYoLAB lays the pin popup out with 0x0
  // buttons, which the extension (correctly) refuses to click.
  const proc = spawn(chrome, [
    '--headless=new', '--mute-audio', '--remote-debugging-port=0', `--user-data-dir=${profile}`,
    `--disable-extensions-except=${extDir}`, `--load-extension=${extDir}`, `--window-size=${windowSize.join(',')}`,
    // Headless Chromium's own screen is 800x600, which cuts off the bottom of the extension's popup.
    `--screen-info={${windowSize.join('x')}}`,
    // Without Chromium's built-in Hangouts extension: its service worker would be paused by the
    // auto-attach below, and one that Chromium stops while it is paused never answers.
    '--disable-component-extensions-with-background-pages',
    // Honored by the extension's own prefers-reduced-motion CSS so infinite marker pulses do not
    // drive 165 Hz repaints on a headless browser; cap BeginMainFrame to 60 Hz on high-Hz monitors
    // while keeping hardware ANGLE/D3D11, and keep background/occluded renderers responsive.
    ...(reducedMotion ? ['--force-prefers-reduced-motion'] : []),
    '--enable-features=ThrottleMainFrameTo60Hz',
    '--disable-renderer-backgrounding', '--disable-background-timer-throttling',
    '--disable-backgrounding-occluded-windows', '--disable-features=UseEcoQoSForBackgroundProcess',
    '--no-first-run', '--no-default-browser-check', `--lang=${lang}`, ...extraArgs, 'about:blank',
  ], { stdio: 'ignore', windowsHide: true });

  let browser = null;
  let closed = false;
  let cleaned = false;
  let closePromise = null;
  const exited = new Promise((resolve) => proc.once('exit', resolve));
  const killSync = () => {
    if (process.platform === 'win32') spawnSync('taskkill', ['/PID', String(proc.pid), '/T', '/F'], { stdio: 'ignore', windowsHide: true });
    else proc.kill('SIGKILL');
  };
  const closeSync = () => {
    if (cleaned) return;
    closed = true;
    cleaned = true;
    if (browser) browser.close();
    killSync();
    for (let i = 0; ; i += 1) {
      try { rmSync(profile, { recursive: true, force: true }); break; } catch (e) {
        if (i === 60) { console.log(`[warn] could not delete the temp profile ${profile}: ${e.message}`); break; }
        Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 250);
      }
    }
  };
  const close = () => {
    if (closePromise) return closePromise;
    closed = true;
    closePromise = (async () => {
      // Snapshot this browser's own PIDs before closing so if a utility process (e.g. StorageService)
      // outlives the main browser PID under heavy disk load, we can terminate it and unlock profile files.
      let ownPids = [];
      if (browser) {
        const info = await browser.send('SystemInfo.getProcessInfo', {}, 500).catch(() => null);
        if (info && Array.isArray(info.processInfo)) ownPids = info.processInfo.map((p) => p.id).filter(Boolean);
        await browser.send('Browser.close', {}, 1500).catch(() => null);
        browser.close();
      }
      const killRemaining = () => {
        for (const pid of ownPids) {
          try { process.kill(pid, 'SIGKILL'); } catch (err) {
            if (err && err.code !== 'ESRCH' && err.code !== 'EPERM') {
              console.log(`[warn] kill(${pid}): ${err.message}`);
            }
          }
        }
      };
      const graceful = await Promise.race([exited.then(() => true), sleep(1500).then(() => false)]);
      if (!graceful) {
        if (process.platform === 'win32') {
          await new Promise((resolve) => {
            const k = spawn('taskkill', ['/PID', String(proc.pid), '/T', '/F'], { stdio: 'ignore', windowsHide: true });
            k.once('exit', resolve);
            k.once('error', resolve);
          });
        } else {
          proc.kill('SIGKILL');
        }
        killRemaining();
      }
      for (let i = 0; ; i += 1) {
        try {
          await rm(profile, { recursive: true, force: true });
          break;
        } catch (e) {
          if (i === 4) killRemaining();
          if (i === 60) { console.log(`[warn] could not delete the temp profile ${profile}: ${e.message}`); break; }
          await sleep(250);
        }
      }
      cleaned = true;
      process.removeListener('exit', closeSync);
    })();
    return closePromise;
  };
  process.once('exit', closeSync);

  try {
    // Chromium may still be writing the file: wait for both lines (port, browser path).
    const endpoint = await waitUntil(async () => {
      const [port, path] = (await readFile(join(profile, 'DevToolsActivePort'), 'utf8')).split('\n');
      return port && path ? `ws://127.0.0.1:${port.trim()}${path.trim()}` : null;
    }, 30000, 50);
    if (!endpoint) throw new Error('Chromium did not expose a DevTools port');
    browser = new Cdp(endpoint);
    await browser.ready;

    let worker = null;
    let attached = false;
    const startWorker = async (session, paused) => {
      if (onWorker) await onWorker(session);
      if (paused) await session.send('Runtime.runIfWaitingForDebugger');
      worker = session;
    };
    browser.on((method, p) => {
      if (method === 'Target.detachedFromTarget' && worker && worker.sessionId === p.sessionId) worker = null;
      if (method !== 'Target.attachedToTarget' || p.targetInfo.type !== 'service_worker') return;
      const session = browser.session(p.sessionId);
      const warn = (e) => { if (!closed) console.log(`[warn] attaching to service worker ${p.targetInfo.url}: ${e.message}`); };
      if (!p.targetInfo.url.includes(EXT_ID)) {
        // The worker of a site: let it run, then leave it alone. In this order, because a session that
        // is detached first never answers.
        (async () => {
          if (p.waitingForDebugger) await session.send('Runtime.runIfWaitingForDebugger');
          await browser.send('Target.detachFromTarget', { sessionId: p.sessionId });
        })().catch(warn);
        return;
      }
      attached = true;
      // A worker that Chromium stopped keeps its session and comes back in it as a "reloaded" target,
      // with every interception gone: forget the old handlers and set it up again.
      const lifecycle = (event) => {
        if (event === 'Inspector.targetCrashed') worker = null;
        if (event !== 'Inspector.targetReloadedAfterCrash') return;
        for (const h of browser.handlers) if (h.sessionId === p.sessionId && h.fn !== lifecycle) browser.handlers.delete(h);
        startWorker(session, true).catch(warn);
      };
      session.on(lifecycle);
      startWorker(session, p.waitingForDebugger).catch(warn);
    });
    await browser.send('Target.setAutoAttach', {
      autoAttach: true, waitForDebuggerOnStart: true, flatten: true,
      filter: [{ type: 'service_worker', exclude: false }, { exclude: true }],
    });

    const boostPriority = async () => {
      if (process.platform !== 'win32' || closed) return;
      const res = await browser.send('SystemInfo.getProcessInfo').catch(() => null);
      if (!res || !Array.isArray(res.processInfo)) return;
      for (const p of res.processInfo) {
        if (!p || !p.id || p.type === 'crashpad_handler') continue;
        try {
          setPriority(p.id, osConstants.priority.PRIORITY_ABOVE_NORMAL);
        } catch (err) {
          if (err && err.code !== 'ESRCH' && err.code !== 'EPERM' && err.code !== 'EACCES') {
            console.log(`[warn] setPriority(${p.id}): ${err.message}`);
          }
        }
      }
    };

    const attachPage = async (targetId) => {
      const { sessionId } = await browser.send('Target.attachToTarget', { targetId, flatten: true });
      const session = browser.session(sessionId);
      await session.send('Page.enable');
      await session.send('Runtime.enable');
      await boostPriority();
      return session;
    };
    const newPage = async () => {
      const { targetId } = await browser.send('Target.createTarget', { url: 'about:blank' });
      return attachPage(targetId);
    };
    // Reuse the initial about:blank tab instead of leaving an idle extra renderer running.
    const { targetInfos: initialPages } = await browser.send('Target.getTargets', {
      filter: [{ type: 'page', exclude: false }, { exclude: true }],
    });
    const page = initialPages.length ? await attachPage(initialPages[0].targetId) : await newPage();
    // Two ways to end up without the worker: on a busy machine Chromium leaves one without any page of
    // its extension hanging in the middle of its start, or stops it; and auto-attach misses one that
    // was just coming up. So keep a page of the extension open and, once a second until the worker is
    // ours, send it a message and attach to it by hand.
    const { targetId } = await browser.send('Target.createTarget', { url: `chrome-extension://${EXT_ID}/manifest.json` });
    const { sessionId } = await browser.send('Target.attachToTarget', { targetId, flatten: true });
    const nudge = async () => {
      browser.session(sessionId).eval(`chrome.runtime.sendMessage({ kind: 'GET_STATE' })`).catch(() => {});
      const { targetInfos } = await browser.send('Target.getTargets', { filter: [{ type: 'service_worker', exclude: false }, { exclude: true }] });
      const missed = targetInfos.find((t) => t.url.includes(EXT_ID));
      if (missed && !attached) await browser.send('Target.attachToTarget', { targetId: missed.targetId, flatten: true });
    };
    const t0 = Date.now();
    let nudges = 0;
    const nextNudgeAt = (n) => (n === 0 ? 0 : n === 1 ? 150 : n === 2 ? 400 : (n - 2) * 1000);
    await waitUntil(async () => {
      if (!worker && Date.now() - t0 >= nextNudgeAt(nudges)) { nudges += 1; await nudge(); }
      return worker;
    }, 40000, 50);
    await browser.send('Target.closeTarget', { targetId });
    if (!worker) throw new Error('extension service worker not found (extension failed to load?)');
    await boostPriority();
    return { browser, page, worker: () => worker, newPage, boostPriority, profile, close };
  } catch (e) {
    await close();
    throw e;
  }
}
