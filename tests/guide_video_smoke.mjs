// Headless end-to-end test for the opt-in Pin Video Guide player (no npm dependencies; Node >= 22).
//
// Runs a copy of extension/ against a mock desktop app on a free port, so it never touches a
// running GenshinHelper, and drives it the way the app does: GUIDE_VIDEO_CMD events over /poll,
// video frames back over POST /guide_video_frame. The Bilibili/YouTube players are replaced by a
// local clip, so the default run is offline. Checks: allowlist and player URLs, no tab opened,
// frame rate, seek, scrub, pause, sound, same-video reuse, preload, missing permission and player
// errors. The same checks run in Chromium and, when it is installed, in Firefox.
//
//   node tests/guide_video_smoke.mjs                  offline, about 20 s
//   node tests/guide_video_smoke.mjs --live           real Bilibili + YouTube, prints start-up times.
//       Chromium runs without a window, headless mode or DevTools: YouTube starves automated ones.
//   node tests/guide_video_smoke.mjs --live-firefox   the same in headless Firefox.
// Browsers: GH_CHROME=<chrome.exe>, else Playwright's Chromium; GH_FIREFOX=<firefox.exe>, else the
// installed one. Exit code 0 = pass, 1 = fail, 2 = skipped.
import { spawn, spawnSync } from 'node:child_process';
import { appendFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const EXT_ID = 'nfkijdoblmphmdljfogooajhbldkeojh';
const LIVE_FIREFOX = process.argv.includes('--live-firefox');
const LIVE = LIVE_FIREFOX || process.argv.includes('--live');
const WATCHDOG_MS = 120000;
const BILI = 'https://www.bilibili.com/video/BV1bCpKe7EGz';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const killers = [];

function findChrome() {
  if (process.env.GH_CHROME && existsSync(process.env.GH_CHROME)) return process.env.GH_CHROME;
  const base = join(process.env.LOCALAPPDATA || '', 'ms-playwright');
  if (!existsSync(base)) return null;
  for (const d of readdirSync(base).filter((n) => /^chromium-\d+$/.test(n)).sort().reverse()) {
    for (const sub of ['chrome-win64', 'chrome-win']) {
      const exe = join(base, d, sub, 'chrome.exe');
      if (existsSync(exe)) return exe;
    }
  }
  return null;
}

function findFirefox() {
  const places = [process.env.GH_FIREFOX, 'C:/Program Files/Mozilla Firefox/firefox.exe', '/usr/bin/firefox', '/Applications/Firefox.app/Contents/MacOS/firefox'];
  return places.find((p) => p && existsSync(p)) || null;
}

const results = [];
function report(name, cond, detail) {
  results.push(Boolean(cond));
  console.log(`  [${cond ? 'OK' : 'FAIL'}] ${name}${cond ? '' : `  -> ${JSON.stringify(detail)}`}`);
}

async function waitFor(pred, timeoutMs = 10000) {
  const t0 = Date.now();
  for (;;) {
    const v = await Promise.resolve().then(pred).catch(() => null); // e.g. a file still being written
    if (v) return v;
    if (Date.now() - t0 > timeoutMs) return null;
    await sleep(20);
  }
}

// The mock desktop app: hands out queued events and records every frame.
async function startMockApp() {
  const app = { frames: [], queue: [], seq: 0, waiting: null, embeds: [] };
  const flush = () => {
    if (!app.waiting || app.queue.length === 0) return;
    const res = app.waiting;
    app.waiting = null;
    res.end(JSON.stringify({ type: 'BATCH', _seq: app.seq, events: app.queue.splice(0) }));
  };
  app.send = (cmd) => {
    app.queue.push({ type: 'GUIDE_VIDEO_CMD', _seq: ++app.seq, engine_active: true, ...cmd });
    app.sentAt = Date.now();
    flush();
  };
  // Questions to the Firefox background page, answered by FIREFOX_TEST_HOOK.
  let onAnswer = null;
  let askNow = null;
  app.ask = (what) => new Promise((r) => {
    onAnswer = r;
    waitFor(() => askNow).then((ask) => { askNow = null; ask(JSON.stringify(what)); });
  });
  const server = createServer((req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    res.setHeader('Content-Type', 'application/json');
    if (url.pathname === '/poll') {
      if (Number(url.searchParams.get('since')) < 0) {
        res.end(JSON.stringify({ type: 'HEARTBEAT', _seq: app.seq, engine_active: true }));
        return;
      }
      app.waiting = res;
      flush();
      setTimeout(() => {
        if (app.waiting !== res) return;
        app.waiting = null;
        res.end(JSON.stringify({ type: 'HEARTBEAT', _seq: app.seq, engine_active: true }));
      }, 2000);
      return;
    }
    if (url.pathname === '/test_question') {
      askNow = (json) => res.end(json);
      return;
    }
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      if (url.pathname === '/guide_video_frame') {
        const q = url.searchParams;
        app.frames.push({
          at: Date.now(),
          sid: Number(q.get('session_id')),
          t: Number(q.get('t')),
          dur: Number(q.get('dur')),
          paused: q.get('paused') === 'true',
          muted: q.get('muted') === 'true',
          end: Number(q.get('end')),
          state: q.get('state'),
          jpeg: Buffer.concat(chunks).length,
          token: req.headers['x-gh-firefox-token'],
        });
      }
      if (url.pathname === '/test_answer') onAnswer(JSON.parse(Buffer.concat(chunks).toString()));
      // Firefox: the player sites live on this server, see makeFirefoxCopy().
      const site = { '/player.html': 'https://player.bilibili.com', '/embed/': 'https://www.youtube.com' };
      const at = Object.keys(site).find((p) => url.pathname.startsWith(p));
      if (at) {
        const real = site[at] + req.url;
        app.embeds.push({ url: real, headers: req.headers });
        res.setHeader('Content-Type', 'text/html');
        res.end(fakePlayerHtml(real));
        return;
      }
      res.end(JSON.stringify({
        ok: true, engine_active: true, language: 'vi', latest_seq: app.seq,
        nav_hud_enabled: true, nav_hud_guide_video_enabled: true,
      }));
    });
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  app.port = server.address().port;
  app.close = () => { server.closeAllConnections(); server.close(); };
  return app;
}

function makeExtensionCopy(dir, appPort, grantOrigins) {
  cpSync(join(ROOT, 'extension'), dir, { recursive: true });
  const mfPath = join(dir, 'manifest.json');
  const mf = JSON.parse(readFileSync(mfPath, 'utf8'));
  mf.host_permissions.push(`http://127.0.0.1:${appPort}/*`);
  if (grantOrigins) {
    // Headless Chromium cannot accept the permission prompt.
    mf.host_permissions.push(...mf.optional_host_permissions);
    delete mf.optional_host_permissions;
  }
  mf.content_scripts = [];
  writeFileSync(mfPath, JSON.stringify(mf));
  const apiBase = ["const API_BASE = 'http://127.0.0.1:8765';", `const API_BASE = 'http://127.0.0.1:${appPort}';`];
  patchFile(join(dir, 'background.js'), [apiBase]);
  patchFile(join(dir, 'guide_video_host.js'), [apiBase]);
  if (LIVE) keepPolling(dir);
}

function patchFile(path, pairs) {
  let src = readFileSync(path, 'utf8');
  for (const [from, to] of pairs) {
    if (!src.includes(from)) throw new Error(`${from} not found in ${path}`);
    src = src.replaceAll(from, to);
  }
  writeFileSync(path, src);
}

// Stands in for an open map tab, which is what keeps the extension polling.
function keepPolling(dir) {
  appendFileSync(join(dir, 'background.js'), '\nports.add({ postMessage() {}, sender: {} });\nensurePolling();\n');
}

// WebDriver may not open or read extension pages, so the background page looks for the test.
const FIREFOX_TEST_HOOK = `
(async () => {
  const look = {
    tabs: async () => (await browser.tabs.query({})).map((t) => t.url),
    players: async () => document.querySelectorAll('iframe').length,
    popup: async () => {
      const tab = await browser.tabs.create({ url: 'popup.html', active: false });
      let state = null;
      for (let i = 0; i < 100 && !(state && state.on); i++) {
        await new Promise((r) => setTimeout(r, 100));
        const view = browser.extension.getViews({ type: 'tab' })[0];
        if (!view || view.document.readyState !== 'complete') continue;
        state = { on: view.document.getElementById('toggle-hud-guide-video').checked,
          text: view.document.getElementById('popup-feedback').textContent.includes('YouTube/Bilibili') };
      }
      await browser.tabs.remove(tab.id);
      return state;
    }
  };
  for (;;) {
    const what = await (await fetch(API_BASE + '/test_question')).json();
    const answer = await look[what]().catch((e) => String(e));
    await fetch(API_BASE + '/test_answer', { method: 'POST', body: JSON.stringify(answer) });
  }
})();
`;

// The real Firefox package. Offline, the two player sites are this test's own server: Firefox has
// no way to answer a request of the background page in their place.
function makeFirefoxCopy(work, dir, appPort) {
  const venv = join(ROOT, '.venv', 'Scripts', 'python.exe');
  const built = spawnSync(existsSync(venv) ? venv : 'python3', [
    join(ROOT, 'scripts', 'build_firefox_xpi.py'), '--stage-dir', dir, '--out', join(work, 'ext.zip'),
  ], { encoding: 'utf8' });
  if (built.status !== 0) throw new Error(`build_firefox_xpi.py failed: ${built.stderr}`);
  const mfPath = join(dir, 'manifest.json');
  const mf = JSON.parse(readFileSync(mfPath, 'utf8'));
  mf.host_permissions.push('http://127.0.0.1/*', ...mf.optional_host_permissions);
  delete mf.optional_host_permissions;
  mf.content_scripts = [];
  writeFileSync(mfPath, JSON.stringify(mf));
  const here = `http://127.0.0.1:${appPort}`;
  const apiBase = ["const API_BASE = 'http://127.0.0.1:8765';", `const API_BASE = '${here}';`];
  // The real token comes from the installed app's native host, which this test must not start.
  patchFile(join(dir, 'background.js'), [["await sendNativeHostMessage({ cmd: 'ping' })", "{ firefox_token: 'test-token' }"]]);
  patchFile(join(dir, 'guide_video_host.js'), LIVE ? [apiBase] : [apiBase,
    ['/^https:\\/\\/(player\\.bilibili\\.com\\/player', '/^http:\\/\\/127\\.0\\.0\\.1:\\d+\\/(player'],
    ['www\\.youtube\\.com\\/embed', 'embed']]);
  patchFile(join(dir, 'background.js'), LIVE ? [apiBase] : [apiBase,
    ["'https://player.bilibili.com/player.html*'", "'http://127.0.0.1/player.html*'"], // no ports in patterns
    ["'https://www.youtube.com/embed/*'", "'http://127.0.0.1/embed/*'"],
    ["'https://player.bilibili.com/*' : 'https://www.youtube.com/*'", "'http://127.0.0.1/*' : 'http://127.0.0.1/*'"],
    ["'||www.youtube.com/embed/'", `'|${here}/embed/'`],
    ['`https://player.bilibili.com/', `\`${here}/`],
    ['`https://www.youtube.com/embed/', `\`${here}/embed/`]]);
  appendFileSync(join(dir, 'background.js'), FIREFOX_TEST_HOOK);
  keepPolling(dir);
}

// Part 60 is a made-up route video whose chest count goes from 41 to 42 at 5 s and to 43 at 9 s.
function fakePlayerHtml(url) {
  if (url.includes('BrokenVideo')) return '<!doctype html><body><video></video><div class="ytp-error">Video unavailable</div>';
  const file = url.includes('&p=60&') ? 'tests/fixtures/guide_video/chest_count.mp4' : 'docs/media/guide/ingame-underground.mp4';
  const clip = readFileSync(join(ROOT, file)).toString('base64');
  return `<!doctype html><body><script>
    const bytes = Uint8Array.from(atob('${clip}'), (c) => c.charCodeAt(0));
    const v = document.createElement('video');
    v.muted = true; v.autoplay = true; v.loop = true;
    v.src = URL.createObjectURL(new Blob([bytes], { type: 'video/mp4' }));
    document.body.id = 'movie_player';
    document.body.seekTo = (t) => { v.currentTime = t; };
    document.body.appendChild(v);
  </script>`;
}

// One headless browser with the extension copy, polling the mock app through a stand-in map tab.
async function startBrowser(chrome, { grantOrigins }) {
  const work = mkdtempSync(join(tmpdir(), 'gh_gv_smoke_'));
  const app = await startMockApp();
  const extDir = join(work, 'ext');
  makeExtensionCopy(extDir, app.port, grantOrigins);
  const proc = spawn(chrome, [
    '--mute-audio', `--user-data-dir=${join(work, 'profile')}`, '--no-first-run', '--no-default-browser-check',
    `--disable-extensions-except=${extDir}`, `--load-extension=${extDir}`,
    ...(LIVE
      ? ['--no-startup-window', '--silent-launch', '--keep-alive-for-test']
      : ['--headless=new', '--remote-debugging-port=0', 'about:blank']),
  ], { stdio: 'ignore' });
  let ws = null;
  killers.push(async () => {
    if (ws) ws.close();
    app.close();
    if (process.platform === 'win32') spawnSync('taskkill', ['/PID', String(proc.pid), '/T', '/F'], { stdio: 'ignore' });
    else proc.kill('SIGKILL');
    for (let i = 0; i < 150 && existsSync(work); i++) { // Windows lets go of the files late
      try { rmSync(work, { recursive: true, force: true }); } catch (e) { await sleep(100); }
    }
  });
  if (LIVE) {
    if (!(await waitFor(() => app.waiting, 30000))) throw new Error('extension did not start polling');
    return { app };
  }

  const portFile = join(work, 'profile', 'DevToolsActivePort');
  const lines = await waitFor(() => existsSync(portFile) && readFileSync(portFile, 'utf8').split('\n').length >= 2
    && readFileSync(portFile, 'utf8').split('\n'), 20000);
  if (!lines) throw new Error('Chromium did not expose a DevTools port');
  ws = new WebSocket(`ws://127.0.0.1:${lines[0].trim()}${lines[1].trim()}`);
  await new Promise((r, j) => { ws.onopen = r; ws.onerror = () => j(new Error('CDP socket error')); });
  let nextId = 0;
  const pending = new Map();
  const send = (method, params = {}, sessionId = undefined) => new Promise((r, j) => {
    const id = ++nextId;
    const timer = setTimeout(() => { pending.delete(id); j(new Error(`CDP ${method} timed out`)); }, 15000);
    pending.set(id, (m) => { clearTimeout(timer); r(m.result || {}); });
    ws.send(JSON.stringify({ id, method, params, sessionId }));
  });

  // Serve the fake player for the embed navigation made by the offscreen document.
  const { embeds } = app;
  ws.onmessage = (ev) => {
    const m = JSON.parse(ev.data);
    if (m.id) {
      const done = pending.get(m.id);
      pending.delete(m.id);
      if (done) done(m);
      return;
    }
    if (m.method === 'Target.attachedToTarget') {
      const { sessionId, targetInfo, waitingForDebugger } = m.params;
      if (!waitingForDebugger) return; // attached on purpose below
      const ours = targetInfo.type === 'other'; // the offscreen document
      (async () => {
        if (ours) {
          await send('Fetch.enable', { patterns: [{ urlPattern: 'https://*', resourceType: 'Document' }] }, sessionId);
        }
        await send('Runtime.runIfWaitingForDebugger', {}, sessionId);
        if (!ours) await send('Target.detachFromTarget', { sessionId });
      })().catch(() => {});
    } else if (m.method === 'Fetch.requestPaused') {
      const { requestId, request } = m.params;
      embeds.push({ url: request.url, headers: request.headers });
      send('Fetch.fulfillRequest', {
        requestId,
        responseCode: 200,
        responseHeaders: [{ name: 'Content-Type', value: 'text/html' }],
        body: Buffer.from(fakePlayerHtml(request.url)).toString('base64'),
      }, m.sessionId).catch(() => {});
    }
  };
  await send('Target.setAutoAttach', {
    autoAttach: true, waitForDebuggerOnStart: true, flatten: true,
    filter: [{ type: 'browser', exclude: true }, { type: 'tab', exclude: true }, {}],
  });

  const { targetId } = await send('Target.createTarget', { url: `chrome-extension://${EXT_ID}/guide_video_host.html` });
  const { sessionId: tabSession } = await send('Target.attachToTarget', { targetId, flatten: true });
  const evalTab = async (expression) => {
    const r = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, tabSession);
    return r.result && r.result.value;
  };
  const connectedOk = await waitFor(() => evalTab(`(() => {
    if (document.readyState !== 'complete' || !window.chrome || !chrome.runtime || !chrome.runtime.connect) return false;
    window.mapPort = chrome.runtime.connect({ name: 'gh-map-tab' });
    setInterval(() => window.mapPort.postMessage({ type: 'PING' }), 3000);
    return true;
  })()`).catch(() => false), 30000);
  if (!connectedOk || !(await waitFor(() => app.waiting, 30000))) throw new Error('extension did not start polling');
  const tabs = () => evalTab('chrome.tabs.query({}).then((l) => l.map((t) => t.pendingUrl || t.url))');
  const players = () => evalTab("chrome.runtime.getContexts({ contextTypes: ['OFFSCREEN_DOCUMENT'] }).then((l) => l.length)");
  // The popup's "Video guide" switch and its message line, once they are as wanted (or after 10 s).
  const popupState = async (wanted) => {
    const popup = await send('Target.createTarget', { url: `chrome-extension://${EXT_ID}/popup.html` });
    const { sessionId } = await send('Target.attachToTarget', { targetId: popup.targetId, flatten: true });
    let state;
    await waitFor(async () => {
      const r = await send('Runtime.evaluate', {
        expression: `({ on: document.getElementById('toggle-hud-guide-video').checked,
          text: document.getElementById('popup-feedback').textContent.includes('YouTube/Bilibili') })`,
        returnByValue: true,
      }, sessionId);
      state = r.result && r.result.value;
      return state && state.on === wanted.on && state.text === wanted.text;
    });
    await send('Target.closeTarget', { targetId: popup.targetId });
    return state;
  };
  return { app, embeds, tabs, players, popupState };
}

// Headless Firefox with the packaged extension, driven over WebDriver BiDi.
async function startFirefox(firefox) {
  const work = mkdtempSync(join(tmpdir(), 'gh_gv_smoke_fx_'));
  const app = await startMockApp();
  const extDir = join(work, 'ext');
  makeFirefoxCopy(work, extDir, app.port);
  const profile = join(work, 'profile');
  mkdirSync(profile);
  const prefs = {
    'remote.prefs.recommended': false, // keep Firefox's own media rules
    'app.update.enabled': false,
    'datareporting.policy.dataSubmissionEnabled': false,
    // Offline: https goes to the mock app as a proxy, which hangs up at once.
    ...(LIVE ? {} : { 'network.proxy.type': 1, 'network.proxy.ssl': '127.0.0.1', 'network.proxy.ssl_port': app.port }),
  };
  writeFileSync(join(profile, 'user.js'), Object.entries(prefs).map(([k, v]) => `user_pref(${JSON.stringify(k)}, ${JSON.stringify(v)});\n`).join(''));
  const proc = spawn(firefox, ['--headless', '--no-remote', '-wait-for-browser', '--profile', profile, '--remote-debugging-port=0', 'about:blank'], { stdio: ['ignore', 'ignore', 'pipe'] });
  let ws = null;
  killers.push(async () => {
    if (ws) ws.close();
    app.close();
    if (process.platform === 'win32') spawnSync('taskkill', ['/PID', String(proc.pid), '/T', '/F'], { stdio: 'ignore' });
    else proc.kill('SIGKILL');
    for (let i = 0; i < 150 && existsSync(work); i++) { // Windows lets go of the files late
      try { rmSync(work, { recursive: true, force: true }); } catch (e) { await sleep(100); }
    }
  });
  let log = '';
  proc.stderr.on('data', (d) => { log += d; });
  const address = await waitFor(() => (log.match(/ws:\/\/\S+/) || [])[0], 20000);
  if (!address) throw new Error('Firefox did not open its remote port');
  ws = new WebSocket(`${address}/session`);
  await new Promise((r, j) => { ws.onopen = r; ws.onerror = () => j(new Error('BiDi socket error')); });
  let nextId = 0;
  const pending = new Map();
  ws.onmessage = (ev) => {
    const m = JSON.parse(ev.data);
    if (pending.has(m.id)) pending.get(m.id)(m);
    pending.delete(m.id);
  };
  const send = (method, params) => new Promise((r, j) => {
    const id = ++nextId;
    const timer = setTimeout(() => { pending.delete(id); j(new Error(`BiDi ${method} timed out`)); }, 15000);
    pending.set(id, (m) => { clearTimeout(timer); if (m.type === 'error') j(new Error(`${method}: ${m.message}`)); else r(m.result); });
    ws.send(JSON.stringify({ id, method, params }));
  });
  await send('session.new', { capabilities: {} });
  await send('webExtension.install', { extensionData: { type: 'path', path: extDir } });
  if (!(await waitFor(() => app.waiting, 30000))) throw new Error('extension did not start polling');
  return { app, embeds: app.embeds, tabs: () => app.ask('tabs'), players: () => app.ask('players'), popupState: () => app.ask('popup') };
}

const pic = (app, sid, from = 0) => app.frames.find((f, i) => i >= from && f.sid === sid && f.jpeg > 1500);

async function runPinPart(name, { app }) {
  const check = (what, cond, detail) => report(`${name}: ${what}`, cond, detail);
  // The pin's part ends at 6.5 s, where the next chest of the same video begins.
  app.send({ action: 'open', session_id: 31, url: `${BILI}?p=72&t=5`, start_secs: 5, end_secs: 6.5, muted: true });
  let part = [];
  let loops = 0;
  await waitFor(() => {
    part = app.frames.filter((f) => f.sid === 31 && f.jpeg > 1500).slice(2).map((f) => f.t);
    loops = part.filter((t, i) => i > 0 && t < part[i - 1] - 1).length;
    return loops >= 2;
  });
  check('the video repeats the pin part and never shows the next one',
    loops >= 2 && Math.max(...part) < 6.6 && Math.min(...part) > 4.9, { loops, max: Math.max(...part), min: Math.min(...part) });

  // The next pin of this video is far away, but its chest is opened at 5 s: 3 s later it is over.
  app.send({ action: 'open', session_id: 32, url: `${BILI}?p=60&t=3`, start_secs: 1, pin_secs: 3, end_secs: 11, muted: true });
  const counted = await waitFor(() => app.frames.find((f) => f.sid === 32 && f.end > 0 && f.end < 10.9), 14000);
  check('the part ends when the chest count goes up', counted && counted.end > 7.4 && counted.end < 8.6, counted || app.frames.at(-1));
  await sleep(3000);
  check('after that the pin part repeats', app.frames.some((f) => f.sid === 32 && f.at > counted.at && f.t < 3) && !app.frames.some((f) => f.sid === 32 && f.t > 8.7), app.frames.at(-1));
}

async function runPlayer(name, b) {
  const { app, embeds } = b;
  const check = (what, cond, detail) => report(`${name}: ${what}`, cond, detail);
  const popup = await b.popupState({ on: true, text: false });
  check('the popup switch is on once the sites are allowed', popup && popup.on && !popup.text, popup);
  const tabsBefore = await b.tabs();
  const open = (sid, url, start = 0) => app.send({ action: 'open', session_id: sid, url, start_secs: start, muted: true });

  open(1, 'https://evil.example/video/BV1bCpKe7EGz');
  open(1, `${BILI}?p=2&t=1&next=evil`);
  await sleep(400);
  check('URLs outside the allowlist open nothing', embeds.length === 0 && (await b.players()) === 0, embeds);

  // A part without a timestamp (?p=72) used to be rejected.
  open(2, `${BILI}?p=72`, 0);
  const first = await waitFor(() => pic(app, 2));
  check('Bilibili part without ?t= plays and sends pictures', first && first.state === 'playing' && first.muted, app.frames.slice(-2));
  check('embed URL is the light player with the pin part',
    embeds.length === 1 && embeds[0].url === 'https://player.bilibili.com/player.html?bvid=BV1bCpKe7EGz&p=72&t=0&danmaku=0&high_quality=0&autoplay=1&muted=1', embeds.map((e) => e.url));
  check('no browser tab is opened', JSON.stringify(await b.tabs()) === JSON.stringify(tabsBefore), await b.tabs());

  // The real app refuses pictures from Firefox without it.
  if (name === 'Firefox') check("pictures carry the app's Firefox token", app.frames.every((f) => f.token === 'test-token'), app.frames.at(-1));

  app.send({ action: 'toggle_mute', session_id: 2 });
  check('sound can be switched on without pausing the video',
    await waitFor(() => { const f = app.frames.at(-1); return f.muted === false && !f.paused; }), app.frames.at(-1));

  app.send({ action: 'play_pause', session_id: 2 });
  await waitFor(() => app.frames.at(-1).paused);
  await sleep(100);
  const nPaused = app.frames.length;
  await sleep(500);
  check('a paused video sends nothing', app.frames.at(-1).paused && app.frames.length - nPaused <= 1, app.frames.length - nPaused);

  // Dragging: many positions in quick succession, then the release position wins. Up to 3 tries: a
  // busy machine may be too slow once, a player that only shows the last position always is.
  let nScrub = 0;
  for (let n = 0; n < 3 && nScrub < 3; n++) {
    const from = app.frames.length;
    for (let i = 1; i <= 12; i++) {
      app.send({ action: 'seek_abs', session_id: 2, time_secs: i * 0.5, final: false });
      await sleep(25);
    }
    app.send({ action: 'seek_abs', session_id: 2, time_secs: 3.25, final: true });
    await sleep(700);
    nScrub = app.frames.slice(from).filter((f) => f.jpeg > 1500).length;
  }
  check('dragging shows pictures on the way', nScrub >= 3, nScrub);
  check('the release position wins and stays paused',
    Math.abs(app.frames.at(-1).t - 3.25) < 0.1 && app.frames.at(-1).paused, app.frames.at(-1));

  const n1 = app.frames.length;
  open(3, `${BILI}?p=72&t=5`, 5);
  const reused = await waitFor(() => pic(app, 3, n1));
  check('another pin in the same video seeks without loading the player again',
    reused && embeds.length === 1 && reused.t >= 4.5 && reused.t < 8, { reused, embeds: embeds.length });

  app.send({ action: 'close' });
  await sleep(300);
  const n2 = app.frames.length;
  await sleep(500);
  check('closing the guide stops the frames', app.frames.length === n2, app.frames.length - n2);

  // The next pin's video gets ready while the guide is closed. Up to 3 pins, for a busy machine.
  let ms = Infinity;
  let ready = null;
  for (let page = 9; page < 12 && !(ms < 300); page++) {
    const loaded = embeds.length + 1;
    app.send({ action: 'preload', url: `${BILI}?p=${page}&t=4`, start_secs: 4 });
    if (!(await waitFor(() => embeds.length === loaded))) break; // not preloaded at all
    await sleep(1200);
    if (page === 9) check('preloading sends nothing to the HUD', app.frames.length === n2, app.frames.length - n2);
    open(40 + page, `${BILI}?p=${page}&t=4`, 4);
    ready = await waitFor(() => pic(app, 40 + page));
    ms = ready && embeds.length === loaded ? ready.at - app.sentAt : Infinity;
    if (!(ms < 300)) app.send({ action: 'close' });
  }
  check('a preloaded video shows within 0.3 s at the pin position', ms < 300 && Math.abs(ready.t - 4) < 0.5, { ms, t: ready && ready.t });

  // Fast target switching: only the last video may end up in the player.
  open(4, 'https://www.bilibili.com/video/av170001?t=2', 2);
  open(5, 'https://www.bilibili.com/video/BV1xx411c7mD?t=3', 3);
  open(6, 'https://www.youtube.com/watch?v=M7lc1UVf-VE&t=4', 4);
  const yt = await waitFor(() => pic(app, 6));
  const last = embeds.at(-1) || { url: '', headers: {} };
  check('YouTube plays through its embed page',
    yt && last.url === 'https://www.youtube.com/embed/M7lc1UVf-VE?autoplay=1&mute=1&playsinline=1&rel=0&start=4', last.url);
  // Chromium adds the header after the point where this test answers the request.
  if (name === 'Firefox') check('YouTube gets the Referer it asks for', last.headers.referer === 'https://tuanminh26596.github.io/Genshin-helper/', last.headers);
  check('no picture of a skipped video is sent',
    !app.frames.some((f) => ((f.sid === 4 || f.sid === 5) && f.jpeg > 0) || (f.sid === 6 && f.jpeg > 0 && Math.abs(f.t - 4) > 3)), app.frames.filter((f) => f.sid === 6)[0]);
  check('one player at a time', (await b.players()) === 1, await b.players());

  open(7, 'https://www.youtube.com/watch?v=BrokenVideo');
  check('a video the site refuses is reported', await waitFor(() => app.frames.some((f) => f.sid === 7 && f.state === 'unavailable')), app.frames.at(-1));

  open(8, `${BILI}?p=3&t=1`, 1);
  await waitFor(() => pic(app, 8));
  // Last, when the tests next to this one have done their heavy work. A busy machine may still drop
  // pictures for a moment; a player with the wrong pace is slow every time.
  const enough = name === 'Firefox' ? 27 : 25; // Firefox's own clock alone would give 25
  let fps = 0;
  for (let i = 0; i < 5 && fps < enough; i++) {
    const n0 = app.frames.length;
    await sleep(2000);
    fps = app.frames.slice(n0).filter((f) => f.jpeg > 1500).length / 2;
  }
  check(`live pictures arrive at ${enough} or more per second (${fps})`, fps >= enough);

  app.send({ action: 'open_external', session_id: 8, url: `${BILI}?p=3&t=7` });
  const ext = await waitFor(async () => (await b.tabs()).find((u) => u === `${BILI}?p=3&t=7`));
  check('open in browser opens one normal tab and closes the player',
    ext && (await waitFor(async () => (await b.players()) === 0)), await b.tabs());
}

async function runWithoutPermission(chrome) {
  const b = await startBrowser(chrome, { grantOrigins: false });
  b.app.send({ action: 'open', session_id: 1, url: `${BILI}?p=2&t=1`, start_secs: 1, muted: true });
  const f = await waitFor(() => b.app.frames.find((x) => x.sid === 1));
  report('a missing site permission is reported instead of loading forever',
    f && f.state === 'no_permission' && (await b.players()) === 0, f);
  const popup = await b.popupState({ on: false, text: true });
  report('the popup switch is off and asks for the permission', popup && !popup.on && popup.text, popup);
}

async function runLive({ app }) {
  const cases = [
    ['Bilibili first video', `${BILI}?p=18&t=611`, 611],
    ['Bilibili same video, other pin', `${BILI}?p=18&t=300`, 300],
    ['Bilibili other part', `${BILI}?p=17&t=60`, 60],
    ['YouTube', 'https://www.youtube.com/watch?v=M7lc1UVf-VE&t=20', 20],
    ['YouTube same video, far pin', 'https://www.youtube.com/watch?v=M7lc1UVf-VE&t=600', 600],
  ];
  if (LIVE_FIREFOX) cases.pop(); // YouTube starves automated browsers after the first minute of a video
  let sid = 0;
  for (const [name, url, start] of cases) {
    app.send({ action: 'open', session_id: ++sid, url, start_secs: start, muted: true });
    const f = await waitFor(() => app.frames.find((x) => x.sid === sid && x.jpeg > 1500 && Math.abs(x.t - start) < 5), 15000);
    report(`${name}: first picture ${f ? ((f.at - app.sentAt) / 1000).toFixed(2) : '-'} s`, f, app.frames.at(-1));
    await sleep(500);
    const n = app.frames.length;
    await sleep(2000);
    console.log(`       ${app.frames.slice(n).filter((x) => x.jpeg > 1500).length / 2} pictures per second`);
    if (sid === 1) {
      app.send({ action: 'toggle_mute', session_id: sid });
      await sleep(1500);
      const now = app.frames.at(-1);
      report(`the video plays on after the sound button (${now.muted ? 'the browser kept it muted' : 'sound on'})`,
        app.frames.filter((x) => x.at > app.sentAt + 500 && x.jpeg > 1500).length > 20, now);
    }
    app.send({ action: 'seek_abs', session_id: sid, time_secs: start + 35, final: true });
    const s = await waitFor(() => app.frames.find((x) => x.sid === sid && x.at > app.sentAt && x.jpeg > 1500 && Math.abs(x.t - start - 35) < 3), 10000);
    report(`${name}: jump ${s ? ((s.at - app.sentAt) / 1000).toFixed(2) : '-'} s`, s, app.frames.at(-1));
  }
  app.send({ action: 'close' });
  app.send({ action: 'preload', url: `${BILI}?p=16&t=90`, start_secs: 90 });
  await sleep(4000);
  app.send({ action: 'open', session_id: ++sid, url: `${BILI}?p=16&t=90`, start_secs: 90, muted: true });
  const p = await waitFor(() => app.frames.find((x) => x.sid === sid && x.jpeg > 1500), 10000);
  report(`Bilibili preloaded next pin: first picture ${p ? ((p.at - app.sentAt) / 1000).toFixed(2) : '-'} s`, p && Math.abs(p.t - 90) < 3, p);
}

const watchdog = setTimeout(async () => {
  console.log(`[FAIL] watchdog: not finished after ${WATCHDOG_MS} ms`);
  await Promise.all(killers.map((k) => k()));
  process.exit(1);
}, WATCHDOG_MS);
const chrome = LIVE_FIREFOX ? null : findChrome();
const firefox = LIVE && !LIVE_FIREFOX ? null : findFirefox();
let code = 0;
if (!chrome && !LIVE_FIREFOX) {
  console.log('[SKIP] no Chromium found (set GH_CHROME or install Playwright Chromium)');
  code = 2;
} else if (LIVE_FIREFOX && !firefox) {
  console.log('[SKIP] no Firefox found (set GH_FIREFOX)');
  code = 2;
} else {
  try {
    if (LIVE_FIREFOX) await runLive(await startFirefox(firefox));
    else if (LIVE) await runLive(await startBrowser(chrome, { grantOrigins: true }));
    else {
      if (!firefox) console.log('  [SKIP] Firefox is not installed (set GH_FIREFOX)');
      // Mostly waiting for videos to play, so every group gets its own browser and all run at once.
      const browsers = [['Chromium', () => startBrowser(chrome, { grantOrigins: true })]];
      if (firefox) browsers.push(['Firefox', () => startFirefox(firefox)]);
      await Promise.all([
        runWithoutPermission(chrome),
        ...browsers.flatMap(([name, start]) => [runPlayer, runPinPart].map((run) => start().then((b) => run(name, b)))),
      ]);
    }
    const failed = results.filter((ok) => !ok).length;
    console.log(failed ? `FAILED ${failed}/${results.length}` : `PASSED ${results.length}/${results.length}`);
    code = failed ? 1 : 0;
  } catch (e) {
    console.log(`[FAIL] ${e.stack || e}`);
    code = 1;
  }
}
clearTimeout(watchdog);
await Promise.all(killers.map((k) => k()));
process.exit(code);
