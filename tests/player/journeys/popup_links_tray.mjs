import { EXT_ID, waitUntil } from '../lib/cdp.mjs';
import { click, untilPage } from '../lib/pages.mjs';
import { untilReads } from '../lib/pins.mjs';
import { closePopup, flip, openConnected, pick, popupIsOpen, shown, untilSurface, waitReq } from '../lib/popup.mjs';

export const id = 'popup-links-tray';
export const title = 'Mọi nút mở liên kết, hướng dẫn, Discord, ủng hộ mở đúng địa chỉ; mọi mục khay hệ thống làm đúng chức năng';
export const covers = ['popup:btn-guide-open', 'popup:btn-discord-open', 'popup:btn-diag-open-discord',
  'popup:btn-donate-momo', 'popup:btn-open-map', 'popup:select-map-provider', 'popup:btn-open-route-hub',
  'popup:btn-open-importer', 'popup:btn-wish-open-paimon', 'popup:btn-paimon-wish',
  'popup:btn-paimon-timeline', 'popup:btn-paimon-achievement', 'popup:btn-switch-game',
  'popup:toggle-autostart', 'route:POST /set_autostart', 'callback:on_set_autostart',
  'event:AUTOSTART_UPDATED', 'route:POST /quick_switch', 'callback:on_quick_switch',
  'tray:on_open_world_map', 'tray:on_launch_borderless', 'tray:on_toggle_engine', 'tray:on_quit'];
// Offline browser: external URLs create targets whose URL we inspect, without ever loading them.
export const world = { session: 'sess_20261127_011306', url: null, offline: true };

export async function run(w, t) {
  const { app } = w;
  const until = (name, pred, ms, what) => untilSurface(app, name, pred, ms, what);

  // Watch created page targets (non-popup) and close them immediately after reading their URL.
  const popupUrl = `chrome-extension://${EXT_ID}/popup.html`;
  const openedTabs = [];
  const handled = new Set((await w.chrome.browser.send('Target.getTargets')).targetInfos.map((x) => x.targetId));
  await w.chrome.browser.send('Target.setDiscoverTargets', { discover: true });
  const unsub = w.chrome.browser.on((method, p) => {
    if (method !== 'Target.targetCreated' && method !== 'Target.targetInfoChanged') return;
    const info = p.targetInfo;
    if (!info || info.type !== 'page' || handled.has(info.targetId)) return;
    if (!info.url || info.url === 'about:blank' || info.url === popupUrl) return;
    handled.add(info.targetId);
    const closed = w.chrome.browser.send('Target.closeTarget', { targetId: info.targetId }).catch(() => null);
    openedTabs.push({ url: info.url, targetId: info.targetId, closed });
  });

  const expectTarget = async (label, action, expectedUrl) => {
    const before = openedTabs.length;
    await action();
    const hit = await waitUntil(() => openedTabs[before], 4000, 30);
    t.check(label, Boolean(hit && hit.url === expectedUrl), { expected: expectedUrl, got: hit && hit.url });
    // Wait until the opened tab and previous popup have finished tearing down before reopening the popup.
    if (hit) {
      await hit.closed;
      await waitUntil(async () => !(await w.chrome.browser.send('Target.getTargets')).targetInfos.some((x) => x.targetId === hit.targetId), 2000, 20);
    }
    await waitUntil(async () => !await popupIsOpen(w), 2000, 20);
  };

  try {
    await app.play(200, 215);
    await until('nav_hud', (o) => o, 8000, 'the Mini-HUD');

    // ---- 1. Popup links, guide, Discord, donate, map providers, tools, wish, quick-switch ----
    // Opening a new active tab closes the extension popup in Chromium, so reopen between external links.
    let popup = await openConnected(w);
    await expectTarget('Guide button on Control tab opens docs #sec-popup',
      () => click(popup, '#btn-guide-open'),
      'https://tuanminh26596.github.io/Genshin-helper/?lang=vi#sec-popup');

    popup = await openConnected(w);
    await click(popup, '#tab-btn-settings');
    await expectTarget('Guide button on Settings tab opens docs #sec-hotkeys',
      () => click(popup, '#btn-guide-open'),
      'https://tuanminh26596.github.io/Genshin-helper/?lang=vi#sec-hotkeys');

    popup = await openConnected(w);
    await expectTarget('Footer Discord button opens community invite',
      () => click(popup, '#btn-discord-open'),
      'https://discord.gg/DdA4qyvqH3');

    popup = await openConnected(w);
    await click(popup, '#btn-diag-toggle');
    await untilPage(popup, `document.querySelector('#diag-drawer').checkVisibility()`, 2000, 'diag drawer');
    await expectTarget('Diagnostics Discord button opens bug-report invite',
      () => click(popup, '#btn-diag-open-discord'),
      'https://discord.gg/FSG2untYs5');

    // Donate drawer: MoMo VietQR toggle + Ko-fi link.
    popup = await openConnected(w);
    await click(popup, '#btn-donate-toggle');
    await untilPage(popup, `document.querySelector('#donate-drawer').checkVisibility()`, 2000, 'donate drawer');
    await click(popup, '#btn-donate-momo');
    const qrShown = await untilPage(popup, `(() => {
      const wrap = document.querySelector('#donate-qr-wrap'), img = document.querySelector('#donate-qr-img');
      return wrap && !wrap.hidden && img && img.complete && img.naturalWidth > 50;
    })()`, 2000, 'MoMo QR image');
    t.check('Donate MoMo button shows the VietQR picture', Boolean(qrShown));
    await click(popup, '#btn-donate-momo');
    t.check('clicking MoMo button again hides the QR', !await shown(popup, '#donate-qr-wrap'));
    await expectTarget('Donate Ko-fi link opens ko-fi.com/minmories',
      () => click(popup, '.donate-kofi'),
      'https://ko-fi.com/minmories');

    // Map provider dropdown + Open Map button.
    for (const [prov, url] of [
      ['kongying', 'https://v3.yuanshen.site/'],
      ['appsample', 'https://genshin-impact-map.appsample.com/'],
      ['miyoushe', 'https://act.mihoyo.com/ys/app/interactive-map/index.html#/map/2'],
      ['hoyolab', 'https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2'],
    ]) {
      popup = await openConnected(w);
      await pick(popup, '#select-map-provider', prov);
      await expectTarget(`Open Map opens ${prov}`, () => click(popup, '#btn-open-map'), url);
    }

    // Tools tab: Route Hub + Cross-Map Importer.
    popup = await openConnected(w);
    await click(popup, '#tab-btn-tools');
    await expectTarget('Route Hub button opens routes.html',
      () => click(popup, '#btn-open-route-hub'),
      `chrome-extension://${EXT_ID}/routes.html`);
    popup = await openConnected(w);
    await click(popup, '#tab-btn-tools');
    await expectTarget('Importer button opens importer.html',
      () => click(popup, '#btn-open-importer'),
      `chrome-extension://${EXT_ID}/importer.html`);

    // Wish tab: all 4 Paimon.moe shortcuts.
    for (const [sel, url] of [
      ['#btn-wish-open-paimon', 'https://paimon.moe/wish/import'],
      ['#btn-paimon-wish', 'https://paimon.moe/wish'],
      ['#btn-paimon-timeline', 'https://paimon.moe/timeline'],
      ['#btn-paimon-achievement', 'https://paimon.moe/achievement'],
    ]) {
      popup = await openConnected(w);
      await click(popup, '#tab-btn-wish');
      await expectTarget(`${sel} opens ${url}`, () => click(popup, sel), url);
    }

    // Tools tab: Start with Windows toggle round-trips via POST /set_autostart and persists on reopen.
    popup = await openConnected(w);
    await click(popup, '#tab-btn-tools');
    await untilPage(popup, `(() => {
      const el = document.querySelector('#toggle-autostart');
      return Boolean(el && !el.disabled && el.checked === true);
    })()`, 3000, 'enabled autostart toggle');
    let autoReq = w.link.log.length;
    await flip(popup, 'toggle-autostart');
    await waitReq(w, '/set_autostart', autoReq);
    t.check('autostart toggle turns off via POST /set_autostart',
      await waitUntil(async () => (await (await fetch(`http://127.0.0.1:${app.port}/status`)).json()).autostart_enabled === false, 3000, 40));
    await closePopup(w);
    popup = await openConnected(w);
    await click(popup, '#tab-btn-tools');
    await untilPage(popup, `(() => {
      const el = document.querySelector('#toggle-autostart');
      return Boolean(el && !el.disabled && el.checked === false);
    })()`, 3000, 'autostart toggle persisted off');
    autoReq = w.link.log.length;
    await flip(popup, 'toggle-autostart');
    await waitReq(w, '/set_autostart', autoReq);
    t.check('autostart toggle turns back on via POST /set_autostart',
      await waitUntil(async () => (await (await fetch(`http://127.0.0.1:${app.port}/status`)).json()).autostart_enabled === true, 3000, 40));
    await closePopup(w);

    // Switch to Game button emits focus -> game and closes popup.
    popup = await openConnected(w);
    await app.desktop({ focus: 'browser', game_open: true });
    const sinceFocus = app.mark();
    await click(popup, '#btn-switch-game');
    const focused = await app.waitEvent((e) => e.ev === 'focus' && e.window === 'game', 3000, 'focus switching to game', sinceFocus);
    t.check('Switch to Game button focuses the game window', focused.window === 'game', focused);
    t.check('no script error in the popup', !popup.errors.length, popup.errors);

    // ---- 2. Minimal System tray actions ----
    await app.tray('open_world_map');
    t.check('tray open_world_map opens the World Map surface',
      Boolean(await until('world_map', (o) => o, 5000, 'World Map opened by tray')));

    // The game already runs here, so the launch item must say so and start nothing.
    await app.tray('launch_borderless');
    t.check('tray launch_borderless answers that the game already runs',
      await untilReads(app, 'toast', 'đang chạy sẵn', 3000));
    // With the game closed, the same item starts it.
    await app.desktop({ game_open: false, focus: 'other' });
    const sinceLaunch = app.mark();
    await app.tray('launch_borderless');
    const launched = await app.waitEvent((e) => e.ev === 'opened', 3000, 'the game started by the tray', sinceLaunch);
    t.check('tray launch_borderless starts the game when it is closed', launched.target === 'genshin-borderless', launched);
    await app.desktop({ game_open: true, focus: 'game' });
    await until('nav_hud', (o) => o, 8000, 'the Mini-HUD after the game is open again');

    // Tray Engine toggle (Standby / Resume).
    await app.tray('toggle_engine');
    t.check('tray toggle_engine pauses engine and hides Mini-HUD',
      Boolean(await until('nav_hud', (o) => !o, 2000, 'Mini-HUD hidden by tray standby')) && await app.until((s) => !s.engine_active, 1500, 'engine paused'));
    await app.tray('toggle_engine');
    const resumePlay = app.mark();
    await app.play(215, 225);
    t.check('tray toggle_engine resumes engine and restores Mini-HUD',
      await app.until((s) => s.engine_active, 1500, 'engine resumed') && Boolean(await until('nav_hud', (o) => o, 4000, 'Mini-HUD back after tray resume')));
    await app.waitEvent((e) => e.ev === 'play_done', 8000, 'resume walk', resumePlay);

    // Tray Quit stops the app cleanly.
    await app.tray('quit');
    const exitCode = await Promise.race([app.exited, new Promise((r) => setTimeout(() => r('timeout'), 6000))]);
    t.check('tray quit exits the app cleanly', exitCode === 0, { exitCode });
  } finally {
    unsub();
  }
}
