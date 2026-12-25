// Shared headless Firefox driver for the offline extension smoke tests.
import { spawn, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');

export function findFirefox() {
  const places = [process.env.GH_FIREFOX, 'C:/Program Files/Mozilla Firefox/firefox.exe', '/usr/bin/firefox', '/Applications/Firefox.app/Contents/MacOS/firefox'];
  return places.find((p) => p && existsSync(p)) || null;
}

export async function waitFor(pred, timeoutMs = 10000) {
  const t0 = Date.now();
  for (;;) {
    const v = await Promise.resolve().then(pred).catch(() => null); // e.g. a file still being written
    if (v) return v;
    if (Date.now() - t0 > timeoutMs) return null;
    await sleep(20);
  }
}

export function stageFirefox(work, dir) {
  const venv = join(ROOT, '.venv', 'Scripts', 'python.exe');
  const built = spawnSync(existsSync(venv) ? venv : 'python3', [
    join(ROOT, 'scripts', 'build_firefox_xpi.py'), '--stage-dir', dir, '--out', join(work, 'ext.zip'),
  ], { encoding: 'utf8', windowsHide: true });
  if (built.status !== 0) throw new Error(`build_firefox_xpi.py failed: ${built.stderr}`);
}

export async function launchFirefox(firefox, work, extDir, extraPrefs, cleanup) {
  const profile = join(work, 'profile');
  mkdirSync(profile);
  const prefs = {
    'remote.prefs.recommended': false, // keep Firefox's own media rules
    'app.update.enabled': false,
    'datareporting.policy.dataSubmissionEnabled': false,
    'media.volume_scale': '0.0',
    ...extraPrefs,
  };
  writeFileSync(join(profile, 'user.js'), Object.entries(prefs).map(([k, v]) => `user_pref(${JSON.stringify(k)}, ${JSON.stringify(v)});\n`).join(''));
  const proc = spawn(firefox, ['--headless', '--no-remote', '-wait-for-browser', '--profile', profile, '--remote-debugging-port=0', 'about:blank'], { windowsHide: true, stdio: ['ignore', 'ignore', 'pipe'] });
  let ws = null;
  cleanup.push(async () => {
    if (ws) ws.close();
    if (process.platform === 'win32') spawnSync('taskkill', ['/PID', String(proc.pid), '/T', '/F'], { windowsHide: true, stdio: 'ignore' });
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
  return send;
}
