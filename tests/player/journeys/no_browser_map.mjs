// Phase 4 E2E journey: Unified HoYoLAB-style pure-Rust Native World Map (0 Chrome).
// Opens via tray("open_world_map"), searches "than dong" in the left sidebar & enables label 5,
// toggles sidebar collapse/expand, pans (disables follow), zooms, recenters via bottom pill,
// opens Pin Inspector Drawer on pin 900101 to lock & mark, switches to Settings drawer (3 tabs),
// captures diagnostic 02_native_ui.png with zero PII leaks, unmarks, and verifies 0-byte close.
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import { homedir, userInfo } from 'node:os';
import { join } from 'node:path';
import { waitUntil } from '../lib/cdp.mjs';

function localHttp(port, method, path, body) {
  return new Promise((resolve, reject) => {
    const payload = body === undefined ? null : Buffer.from(JSON.stringify(body), 'utf8');
    const req = http.request({
      host: '127.0.0.1',
      port,
      method,
      path,
      headers: payload ? {
        'Content-Type': 'application/json',
        'Content-Length': String(payload.length),
      } : {},
      timeout: 15000,
    }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => {
        const text = Buffer.concat(chunks).toString('utf8');
        try {
          resolve({ status: res.statusCode, body: JSON.parse(text) });
        } catch {
          resolve({ status: res.statusCode, body: text });
        }
      });
    });
    req.on('error', reject);
    req.on('timeout', () => req.destroy(new Error(`localHttp timeout ${method} ${path}`)));
    if (payload) req.write(payload);
    req.end();
  });
}

export const id = 'no-browser-map';
export const title = 'No Browser Map: Bản đồ hợp nhất kiểu HoYoLAB thuần Rust — lọc "than dong", thu gọn thanh bên, kéo/zoom/về NV, ngăn ghim & Cài đặt 3 tab, 02_native_ui.png, đóng sạch 0 MB';
export const covers = ['tray:on_open_world_map'];
export const world = {
  session: 'sess_20261127_011306',
  browser: false,
  frames: 'full',
  config: { radar_enabled: true, chest_search_radius: 120 },
};

const SEED_PIN_ID = 900101;
const SEED_LAT = -7185.0;
const SEED_LNG = -5075.0;

function seedLocalCatalog(app) {
  const cacheDir = join(app.local, 'cache');
  mkdirSync(cacheDir, { recursive: true });
  writeFileSync(
    join(cacheDir, 'crossmap_hoyo_pts_map2_v1.json'),
    JSON.stringify({
      retcode: 0,
      data: {
        point_list: [
          {
            id: SEED_PIN_ID,
            label_id: 5,
            x_pos: SEED_LNG,
            y_pos: SEED_LAT,
            display_state: 1,
            area_id: 2,
            z_level: 0,
            icon_sign: 0,
            point_group: null,
          },
          {
            id: 900202,
            label_id: 5,
            x_pos: SEED_LNG + 35.0,
            y_pos: SEED_LAT + 25.0,
            display_state: 1,
            area_id: 2,
            z_level: 0,
            icon_sign: 0,
            point_group: null,
          },
        ],
      },
    }),
  );
  writeFileSync(
    join(cacheDir, 'crossmap_hoyo_tree_map2_v1.json'),
    JSON.stringify({
      retcode: 0,
      data: {
        tree: [
          {
            id: 1,
            name: 'Thần Đồng',
            icon: '',
            children: [{ id: 5, name: 'Phong Thần Đồng', icon: '', children: [] }],
          },
          {
            id: 2,
            name: 'Rương',
            icon: '',
            children: [{ id: 17, name: 'Rương Thường', icon: '', children: [] }],
          },
        ],
      },
    }),
  );
}

async function clickWmTarget(app, targetStr) {
  const st = await app.send('wm_state');
  const hit = (st.hits || []).find((h) => h.target === targetStr);
  if (!hit) {
    throw new Error(`world_map hit target not found: ${targetStr}; available=${(st.hits || []).map((h) => h.target).join(', ')}`);
  }
  return app.send('wm_click', { x: hit.x + hit.w * 0.5, y: hit.y + hit.h * 0.5 });
}

function findPersonalDataLeaks(dir, appHome) {
  const user = userInfo().username || '';
  const home = homedir() || '';
  const checks = [
    ['usersPath', /:[\\/]users[\\/]/i],
    ...(home.length >= 4 ? [['homedir', new RegExp(home.replace(/[.*+?^${}()|[\]\\]/g, '\\$&').replace(/\\\\/g, '[\\\\/]'), 'i')]] : []),
    ...(appHome.length >= 4 ? [['appHome', new RegExp(appHome.replace(/[.*+?^${}()|[\]\\]/g, '\\$&').replace(/\\\\/g, '[\\\\/]'), 'i')]] : []),
    ...(user.length >= 3 ? [['username', new RegExp(`\\b${user.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\b`, 'i')]] : []),
  ];
  const leaks = [];
  for (const name of ['03_report.json', '05_user_note.txt', '06_app_log.txt']) {
    const full = join(dir, name);
    if (!existsSync(full)) continue;
    const text = readFileSync(full, 'utf8');
    for (const [label, rx] of checks) {
      if (rx.test(text)) leaks.push({ file: name, kind: label });
    }
  }
  return leaks;
}

export async function run(w, t) {
  t.check('zero Chromium launched', w.chrome === null && w.link === null && w.page === null);
  seedLocalCatalog(w.app);

  // Seed HoYoLAB zero-login baseline snapshot with empty active_label_ids so we enable via sidebar.
  const seedRes = await localHttp(w.app.port, 'POST', '/local_sync', {
    action: 'ingest_snapshot',
    provider: 'hoyolab',
    account_hash: 'hoyolab:0123456789abcdef',
    logged_in: true,
    map_id: 2,
    marked_ids: [],
    active_label_ids: [],
  });
  t.check('seeded baseline snapshot for map 2', seedRes.status === 200 && seedRes.body.ok === true, seedRes.body);

  await w.app.play(290, 315);

  // Open unified pure-Rust World Map via tray menu.
  await w.app.send('tray', { action: 'open_world_map' });
  const wmOpen = await w.app.send('wm_state');
  const appStateOpen = await w.app.state();
  const wmSurf = (appStateOpen.surfaces || []).find((s) => s.name === 'world_map');
  t.check('World Map opens on virtual desktop with presents >= 1',
    Boolean(wmSurf && wmSurf.visible && wmSurf.presents >= 1 && wmOpen.open === true),
    { wmSurf, open: wmOpen.open, perf: wmOpen.perf });

  // Sidebar search with Vietnamese diacritic folding + enable category 5.
  await clickWmTarget(w.app, 'FocusSearch');
  await w.app.send('wm_type', { text: 'than dong' });
  const afterType = await w.app.send('wm_state');
  const hasLabel5 = (afterType.hits || []).some((h) => h.target === 'ToggleLabel(5)');
  const filteredOut17 = !(afterType.hits || []).some((h) => h.target === 'ToggleLabel(17)');
  t.check('sidebar search "than dong" filters to Phong Thần Đồng (label 5)',
    afterType.search_query === 'than dong' && hasLabel5 && filteredOut17,
    { q: afterType.search_query, hasLabel5, filteredOut17 });
  await clickWmTarget(w.app, 'ToggleLabel(5)');

  // Collapse & expand sidebar.
  await clickWmTarget(w.app, 'ToggleSidebar');
  const collapsed = await w.app.send('wm_state');
  t.check('ToggleSidebar collapses left pin sidebar', collapsed.sidebar_collapsed === true, collapsed);
  await clickWmTarget(w.app, 'ToggleSidebar');
  const expanded = await w.app.send('wm_state');
  t.check('ToggleSidebar re-expands left pin sidebar', expanded.sidebar_collapsed === false, expanded);

  // Drag-pan disables follow and shows floating Recenter pill.
  const beforeDrag = expanded;
  const afterDrag = await w.app.send('wm_drag', { x0: 680, y0: 390, x1: 780, y1: 440 });
  t.check('drag-pan disables follow_player and shifts camera',
    afterDrag.follow_player === false
    && Math.abs(afterDrag.center_wx - beforeDrag.center_wx) > 1.0,
    { before: beforeDrag.center_wx, after: afterDrag.center_wx, follow: afterDrag.follow_player });

  // Zoom in increases zoom level.
  const afterZoom = await w.app.send('wm_zoom', { x: 680, y: 390, delta: 0.5 });
  t.check('zoom increases camera zoom', afterZoom.zoom > afterDrag.zoom, { before: afterDrag.zoom, after: afterZoom.zoom });

  // Click Recenter pill (wait until player_pos arrives from CV tracking) -> snaps back and re-enables follow_player.
  const hasRecenter = await waitUntil(async () => {
    const st = await w.app.send('wm_state');
    return (st.hits || []).some((h) => h.target === 'CenterPlayer') ? st : null;
  }, 10000, 100);
  t.check('floating Recenter pill appears once panned away from player', Boolean(hasRecenter));
  await clickWmTarget(w.app, 'CenterPlayer');
  const afterCenter = await w.app.send('wm_state');
  t.check('CenterPlayer re-enables follow_player', afterCenter.follow_player === true, afterCenter);

  // Wait for pin 900101 hit region & open Pin Inspector Drawer.
  const hasPinHit = await waitUntil(async () => {
    const st = await w.app.send('wm_state');
    return (st.hits || []).some((h) => h.target === `PinHit("${SEED_PIN_ID}")`) ? st : null;
  }, 8000, 100);
  t.check('pin 900101 rendered with clickable hit region after sidebar toggle', Boolean(hasPinHit), {
    pinHits: (afterCenter.hits || []).filter((h) => h.target.startsWith('PinHit')).map((h) => h.target),
  });

  await clickWmTarget(w.app, `PinHit("${SEED_PIN_ID}")`);
  const withPinDrawer = await w.app.send('wm_state');
  const hasLockBtn = (withPinDrawer.hits || []).some((h) => h.target === `DrawerToggleLock("${SEED_PIN_ID}")`);
  const hasMarkBtn = (withPinDrawer.hits || []).some((h) => h.target === `DrawerToggleMark("${SEED_PIN_ID}")`);
  t.check('clicking pin opens PinDetail right drawer with Lock & Mark',
    withPinDrawer.right_drawer === 'pin_detail'
    && withPinDrawer.selected_pin_id === String(SEED_PIN_ID)
    && hasLockBtn && hasMarkBtn,
    { drawer: withPinDrawer.right_drawer, selected: withPinDrawer.selected_pin_id, hasLockBtn, hasMarkBtn });

  // Lock pin 900101 via Drawer button.
  await clickWmTarget(w.app, `DrawerToggleLock("${SEED_PIN_ID}")`);
  const lockedState = await w.app.state();
  const isLocked = String(lockedState?.nav?.locked_target_id || '') === String(SEED_PIN_ID)
    && String(lockedState?.nav?.user_locked_id || '') === String(SEED_PIN_ID);
  t.check('Lock button locks pin 900101 on Mini-HUD', isLocked, { nav: lockedState?.nav });

  // Mark pin 900101 via Drawer button -> verify pending_ops >= 1 in /local_sync.
  await clickWmTarget(w.app, `DrawerToggleMark("${SEED_PIN_ID}")`);
  const syncAfterMark = await localHttp(w.app.port, 'GET', '/local_sync');
  t.check('Mark button enqueues pending mark op in SyncJournalStore',
    syncAfterMark.status === 200 && Number(syncAfterMark.body.pending_ops || 0) >= 1,
    syncAfterMark.body);

  // Open Settings drawer -> mutually exclusive with PinDetail, cycle all 3 tabs.
  await clickWmTarget(w.app, 'ToggleSettingsDrawer');
  const stCtrl = await w.app.send('wm_state');
  t.check('Settings drawer opens Control tab and clears PinDetail',
    stCtrl.right_drawer === 'settings_control' && stCtrl.selected_pin_id === null,
    { drawer: stCtrl.right_drawer, selected: stCtrl.selected_pin_id });

  await clickWmTarget(w.app, 'SettingsTab(Hotkeys)');
  const stHk = await w.app.send('wm_state');
  t.check('Settings Hotkeys tab switches cleanly', stHk.right_drawer === 'settings_hotkeys', { drawer: stHk.right_drawer });

  await clickWmTarget(w.app, 'SettingsTab(RoutesDiag)');
  const stRd = await w.app.send('wm_state');
  t.check('Settings RoutesDiag tab switches cleanly', stRd.right_drawer === 'settings_routes_diag', { drawer: stRd.right_drawer });

  // Trigger diagnostic capture while unified World Map is open -> verify 02_native_ui.png + zero PII.
  const diagRoot = join(w.app.roaming, 'diagnostics');
  const beforeDiag = new Set(existsSync(diagRoot) ? readdirSync(diagRoot) : []);
  const diagRes = await localHttp(w.app.port, 'POST', '/trigger_diagnostic', {
    note: 'phase4 unified world map check',
    source: 'no_browser_map',
  });
  t.check('diagnostic HTTP trigger succeeds', diagRes.status === 200, diagRes.body);
  const folder = await waitUntil(
    () => (existsSync(diagRoot) ? readdirSync(diagRoot).find((f) => /^diag_/.test(f) && !f.endsWith('.zip') && !beforeDiag.has(f) && existsSync(join(diagRoot, f, '03_report.json'))) : null),
    10000,
    60,
  );
  t.check('diagnostic bundle created while unified World Map is open', Boolean(folder), { folder });
  if (folder) {
    const bdir = join(diagRoot, folder);
    const hasNativePng = existsSync(join(bdir, '02_native_ui.png'));
    const report = JSON.parse(readFileSync(join(bdir, '03_report.json'), 'utf8'));
    const leaks = findPersonalDataLeaks(bdir, w.app.home);
    t.check('02_native_ui.png included (source=native_world_map) with zero PII leaks',
      hasNativePng
      && report.native_ui_capture?.included === true
      && report.native_ui_capture?.source === 'native_world_map'
      && report.engine_health?.native_ui_perf?.window_open === true
      && leaks.length === 0,
      {
        hasNativePng,
        native_ui_capture: report.native_ui_capture,
        native_ui_perf: report.engine_health?.native_ui_perf,
        leaks,
      });
  }

  // Close Settings drawer, reveal marked pins to unmark pin 900101 via PinDetail drawer, then close window.
  await clickWmTarget(w.app, 'DrawerClose');
  await clickWmTarget(w.app, 'ToggleShowMarked');
  const withMarkedShown = await waitUntil(async () => {
    const st = await w.app.send('wm_state');
    return (st.hits || []).some((h) => h.target === `PinHit("${SEED_PIN_ID}")`) ? st : null;
  }, 8000, 100);
  t.check('marked pin 900101 reappears when Show marked is enabled', Boolean(withMarkedShown));
  await clickWmTarget(w.app, `PinHit("${SEED_PIN_ID}")`);
  await clickWmTarget(w.app, `DrawerToggleMark("${SEED_PIN_ID}")`);
  await clickWmTarget(w.app, 'ToggleShowMarked');

  // Close unified World Map and verify full teardown (surface removed, 0 surface_bytes, 0 cache_bytes).
  await w.app.send('wm_close');
  const afterCloseState = await w.app.state();
  const afterCloseWm = await w.app.send('wm_state');
  const wmGone = !(afterCloseState.surfaces || []).some((s) => s.name === 'world_map');
  t.check('closing World Map destroys surface and frees surface_bytes & cache_bytes to 0',
    wmGone
    && afterCloseWm.open === false
    && afterCloseWm.perf?.window_open === false
    && Number(afterCloseWm.perf?.surface_bytes || 0) === 0
    && Number(afterCloseWm.perf?.cache_bytes || 0) === 0,
    { wmGone, afterCloseWm });
}
