// Download through the real isolated content script, with and without a page intercepting clicks.
import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { findFirefox, launchFirefox, stageFirefox, waitFor } from './firefox_bidi.mjs';

const firefox = findFirefox();
if (!firefox) {
  console.log('[SKIP] Firefox download: no Firefox installed (set GH_FIREFOX)');
  process.exit(0);
}

const work = mkdtempSync(join(tmpdir(), 'gh_download_fx_'));
const downloads = join(work, 'downloads');
const ext = join(work, 'ext');
const cleanup = [];
const server = createServer((req, res) => {
  res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
  res.end(`<!doctype html><body><script>
    window.addEventListener('message', ({data}) => {
      if (data?.dir === 'to-page' && data.kind === 'BRIDGE_READY') window.ready = true;
    });
  </script></body>`);
});
server.on('connect', (_, socket) => socket.destroy());
const watchdog = setTimeout(async () => {
  console.error('[FAIL] Firefox download timed out');
  await Promise.all(cleanup.map((fn) => fn()));
  process.exit(1);
}, 13000);

async function request(filename, content, intercept) {
  let clicks = 0;
  if (intercept) {
    const block = (e) => {
      clicks++;
      e.preventDefault();
      window.open('about:blank');
    };
    document.addEventListener('click', block, true);
    document.addEventListener('click', block, false);
  }
  return new Promise((resolve) => {
    window.addEventListener('message', ({ data }) => {
      if (data?.kind === 'TRIGGER_DOWNLOAD_RESULT' && data.reqId === filename) {
        resolve(JSON.stringify({ ok: data.ok, error: data.error, clicks }));
      }
    });
    window.postMessage({ __gh_ext: true, dir: 'to-isolated', kind: 'TRIGGER_DOWNLOAD',
      reqId: filename, filename, content, mimeType: 'application/json;charset=utf-8' }, location.origin);
  });
}

try {
  mkdirSync(downloads);
  stageFirefox(work, ext);
  // Only the map bridge is needed. Keep its code intact and isolate it from the native host.
  const path = join(ext, 'manifest.json');
  const mf = JSON.parse(readFileSync(path, 'utf8'));
  const bridge = mf.content_scripts.find((s) => s.js.includes('content_bridge.js'));
  const origin = 'http://act.hoyolab.com';
  mf.content_scripts = [{ ...bridge, matches: [origin + '/*'], js: ['content_bridge.js'] }];
  mf.host_permissions = [origin + '/*'];
  delete mf.background;
  writeFileSync(path, JSON.stringify(mf));

  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const port = server.address().port;
  const send = await launchFirefox(firefox, work, ext, {
    'network.proxy.type': 1, 'network.proxy.http': '127.0.0.1', 'network.proxy.http_port': port,
    'network.proxy.ssl': '127.0.0.1', 'network.proxy.ssl_port': port,
    'dom.security.https_first': false,
    'browser.download.dir': downloads, 'browser.download.folderList': 2,
    'browser.download.useDownloadDir': true, 'browser.download.alwaysOpenPanel': false,
    'browser.helperApps.neverAsk.saveToDisk': 'application/json',
  }, cleanup);
  const [{ context }] = (await send('browsingContext.getTree', {})).contexts;
  await send('browsingContext.navigate', { context, url: origin + '/interactive-map/', wait: 'complete' });
  const evaluate = async (expression) => {
    const r = await send('script.evaluate', { expression, target: { context }, awaitPromise: true });
    if (r.type === 'exception') throw new Error(r.exceptionDetails.text);
    return r.result.value;
  };
  assert.ok(await waitFor(() => evaluate('window.ready'), 2500), 'map bridge did not load');
  for (const intercept of [false, true]) {
    const filename = intercept ? 'map 36 (blocked).json' : 'map 34.json';
    const content = JSON.stringify({ name: 'Bản đồ ⛰', intercept }) + '\n';
    const args = [filename, content, intercept].map((v) => JSON.stringify(v)).join(',');
    const reply = JSON.parse(await evaluate(`(${request})(${args})`));
    assert.deepEqual(reply, { ok: true, error: null, clicks: 0 });
    const saved = await waitFor(() => readdirSync(downloads).includes(filename)
      && readFileSync(join(downloads, filename)).equals(Buffer.from(content)), 3000);
    assert.ok(saved, `wrong name or bytes for ${filename}: ${readdirSync(downloads)}`);
    console.log(`[PASS] Firefox saved ${filename} with exact UTF-8 bytes, page clicks: ${reply.clicks}`);
  }
} finally {
  server.closeAllConnections();
  server.close();
  await Promise.all(cleanup.map((fn) => fn()));
  clearTimeout(watchdog);
  rmSync(work, { recursive: true, force: true });
}
