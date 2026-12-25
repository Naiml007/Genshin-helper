import http from 'node:http';
import { basename } from 'node:path';
import { App } from '../lib/app.mjs';
import { waitUntil } from '../lib/cdp.mjs';
import { click, untilPage } from '../lib/pages.mjs';
import { closePopup, openConnected, photographPopup, pick, shown, textOf, waitReq } from '../lib/popup.mjs';

export const id = 'popup-update';
export const title = 'Kiểm tra cập nhật qua máy chủ giả nội bộ: hiện huy hiệu và ngăn cập nhật, mở trang GitHub, lưu chế độ cập nhật';
export const covers = ['popup:btn-update-primary', 'popup:btn-update-github', 'popup:select-update-mode',
  'tray:on_check_update', 'route:POST /app_update', 'callback:on_app_update'];
// Keep startup auto-check off so the initial boot before the mock server starts never contacts real GitHub.
export const world = {
  session: 'sess_20261127_011306',
  url: null,
  offline: true,
  config: { app_update_mode: 'off', auto_check_app_updates: false },
};

const RELEASE_URL = 'https://github.com/tuanminh26596/Genshin-helper/releases/tag/v9.9.9';

function startMockReleaseServer() {
  const hits = [];
  let port = 0;
  const server = http.createServer((req, res) => {
    hits.push({ method: req.method, url: req.url });
    if (req.url === '/repos/tuanminh26596/Genshin-helper/releases/latest') {
      const payload = {
        tag_name: 'v9.9.9',
        name: 'Genshin Helper v9.9.9',
        body: 'Mock release notes: radar & updater check.',
        published_at: '2026-12-25T00:00:00Z',
        draft: false,
        html_url: RELEASE_URL,
        // Deliberately omit SHA256SUMS.txt so can_one_click is false and switching to "auto" never downloads or installs.
        assets: [{
          name: 'GenshinHelper-Setup-9.9.9.exe',
          browser_download_url: `http://127.0.0.1:${port}/GenshinHelper-Setup-9.9.9.exe`,
          size: 12345678,
        }],
      };
      res.writeHead(200, { 'Content-Type': 'application/json', ETag: '"mock-v9-9-9"' });
      res.end(JSON.stringify(payload));
      return;
    }
    res.writeHead(404);
    res.end('not found');
  });
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => {
    port = server.address().port;
    resolve({
      port,
      hits,
      close: () => { server.closeAllConnections(); server.close(); },
    });
  }));
}

export async function run(w, t) {
  const mock = await startMockReleaseServer();
  const createdTabs = [];
  const existingTargets = new Set((await w.chrome.browser.send('Target.getTargets')).targetInfos.map((x) => x.targetId));
  await w.chrome.browser.send('Target.setDiscoverTargets', { discover: true });
  const unsub = w.chrome.browser.on((method, p) => {
    if (method !== 'Target.targetCreated' && method !== 'Target.targetInfoChanged') return;
    const info = p.targetInfo;
    if (!info || info.type !== 'page' || existingTargets.has(info.targetId)) return;
    if (info.url && info.url.startsWith('https://')) {
      createdTabs.push(info.url);
      existingTargets.add(info.targetId);
      w.chrome.browser.send('Target.closeTarget', { targetId: info.targetId }).catch(() => null);
    }
  });

  try {
    // Restart app on the same home with GH_UPDATE_API_BASE pointing at our local mock server.
    const { home, session } = w.app;
    await w.app.close({ keepHome: true });
    w.app = await App.start({
      session: basename(session),
      home,
      env: { GH_UPDATE_API_BASE: `http://127.0.0.1:${mock.port}` },
    });
    w.link.pointTo(w.app);

    let popup = await openConnected(w);
    await click(popup, '#version-badge');
    await untilPage(popup, `document.querySelector('#update-drawer').checkVisibility()`, 2000, 'the update drawer');

    // Trigger manual update check -> hits our mock release server only.
    let req = w.link.log.length;
    await click(popup, '#btn-update-primary');
    await waitReq(w, '/app_update', req);
    await untilPage(popup,
      `document.querySelector('#version-badge').classList.contains('has-update')
        && document.querySelector('#version-badge .btn-label').textContent.trim() === 'v9.9.9'`,
      5000, 'version badge showing available update v9.9.9');
    t.check('update check hits the local mock release server', mock.hits.some((h) => h.url.endsWith('/releases/latest')), mock.hits);
    t.check('version badge and drawer show v9.9.9 and release notes',
      await textOf(popup, '#update-ver-latest') === 'v9.9.9'
      && await shown(popup, '#update-ver-latest')
      && (await textOf(popup, '#update-notes-box')).includes('Mock release notes'),
      { latest: await textOf(popup, '#update-ver-latest'), notes: await textOf(popup, '#update-notes-box') });
    await photographPopup(popup, t.dir, 'update_available');

    // Mode setting reaches the app and persists in config.json.
    for (const mode of ['notify', 'auto', 'off']) {
      req = w.link.log.length;
      await pick(popup, '#select-update-mode', mode);
      await waitReq(w, '/app_update', req);
      t.check(`update mode "${mode}" is saved in config.json`, w.app.config().app_update_mode === mode, w.app.config().app_update_mode);
    }

    // GitHub button opens the mock release URL in a new tab (blocked from network by offline mode).
    const beforeTabs = createdTabs.length;
    await click(popup, '#btn-update-github');
    const ghUrl = await waitUntil(() => createdTabs[beforeTabs], 3000, 40);
    t.check('GitHub Releases button opens the release page URL', ghUrl === RELEASE_URL, { ghUrl, createdTabs });

    t.check('no installer binary was ever requested or started', !mock.hits.some((h) => h.url.endsWith('.exe')), mock.hits);
    t.check('no script error in the popup', !popup.errors.length, popup.errors);

    // Reopen popup: mode and available update state remain shown.
    await closePopup(w);
    popup = await openConnected(w);
    await click(popup, '#version-badge');
    await untilPage(popup, `document.querySelector('#update-drawer').checkVisibility()`, 2000, 'update drawer reopened');
    t.check('reopened popup keeps update badge and saved mode',
      await popup.eval(`document.querySelector('#select-update-mode').value === 'off' && document.querySelector('#version-badge').classList.contains('has-update')`),
      { mode: await popup.eval(`document.querySelector('#select-update-mode').value`) });
    await closePopup(w);

    // Reported 2026-12-25: handle_tray_update_click() in rust/crates/gh-app/src/updater.rs:1958-1963
    // locks self.updater.inner and calls release_page_url() (line 671) which locks the same mutex,
    // deadlocking the tray thread. Run this last so the deadlock cannot affect earlier checks.
    const sinceTray = w.app.mark();
    let trayOpened = null;
    let trayErr = null;
    try {
      await w.app.send('tray', { action: 'check_update' }, 2500);
      trayOpened = await w.app.waitEvent((e) => e.ev === 'opened', 2500, 'opened event from tray check_update', sinceTray);
    } catch (e) {
      trayErr = e.message;
    }
    t.known('tray check_update opens the release URL without deadlocking',
      Boolean(trayOpened && trayOpened.target === RELEASE_URL), trayOpened || trayErr);
  } finally {
    unsub();
    mock.close();
  }
}
