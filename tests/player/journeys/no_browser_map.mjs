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
export const title = 'No Browser Map: Bản đồ hợp nhất kiểu HoYoLAB thuần Rust — Alt+M mở/đóng 3 trạng thái, lọc "than dong", thu gọn thanh bên, kéo/zoom/về NV, chuột phải ghim nhanh, ngăn ghim & Cài đặt 3 tab, 02_native_ui.png, đóng sạch 0 MB';
export const covers = [
  'tray:on_open_world_map',
  'hotkey:world_map_toggle',
  'overlay:GenshinHelperWorldMap_1',
  'worldmap:FocusSearch',
  'worldmap:ToggleLabel',
  'worldmap:ToggleFocusLabel',
  'worldmap:ClearFocusKeys',
  'worldmap:ToggleSidebar',
  'worldmap:ToggleWaypoints',
  'worldmap:CenterPlayer',
  'worldmap:ToggleRegionPicker',
  'worldmap:SelectMap',
  'worldmap:SavePreset',
  'worldmap:DeletePreset',
  'worldmap:PinHit',
  'worldmap:DrawerToggleLock',
  'worldmap:DrawerToggleMark',
  'worldmap:UnlockTarget',
  'worldmap:ToggleManualPick',
  'worldmap:ToggleSettingsDrawer',
  'worldmap:SettingsTab',
  'worldmap:DrawerClose',
  'worldmap:ToggleShowMarked',
  'worldmap:ToggleRoutesDrawer',
  'worldmap:RoutesTab',
  'worldmap:BuildTspFromVisiblePins',
  'worldmap:ToggleRouteSectionsDrawer',
  'worldmap:FocusActiveRouteSection',
  'worldmap:ToggleRouteAutoPass',
  'worldmap:ToggleRouteAutoDetour',
  'worldmap:DeleteSavedRoute',
];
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
  // Immediately release the synthetic snapshot's 10s poll lease so offline journal marks run without waiting.
  const closeLeaseRes = await localHttp(w.app.port, 'POST', '/tab_visibility', {
    tab_id: 'seed_tab',
    provider: 'hoyolab',
    visible: false,
    closing: true,
    no_tabs_remaining: true,
  });
  t.check('cleared synthetic poll lease via /tab_visibility', closeLeaseRes.status === 200, closeLeaseRes.body);

  await w.app.play(290, 315);

  // Verify Alt+M opens, brings to front when unfocused, and closes cleanly when foreground.
  await w.app.press('alt+m');
  const wmByHk = await waitUntil(async () => {
    const st = await w.app.send('wm_state');
    return st.open === true ? st : null;
  }, 5000, 60);
  t.check('Alt+M opens World Map from closed state', Boolean(wmByHk));
  await w.app.send('wm_set_fg', { fg: false });
  await w.app.press('alt+m');
  const wmFocusedByHk = await waitUntil(async () => {
    const st = await w.app.send('wm_state');
    return st.open === true ? st : null;
  }, 5000, 60);
  t.check('Alt+M brings unfocused World Map to front without closing', Boolean(wmFocusedByHk));
  await w.app.send('wm_set_fg', { fg: true });
  await w.app.press('alt+m');
  const wmClosedByHk = await waitUntil(async () => {
    const st = await w.app.send('wm_state');
    return st.open === false && Number(st.perf?.surface_bytes || 0) === 0 ? st : null;
  }, 5000, 60);
  t.check('Alt+M closes World Map to 0 bytes when foreground', Boolean(wmClosedByHk));

  // Open unified pure-Rust World Map via tray menu.
  await w.app.send('tray', { action: 'open_world_map' });
  const wmOpen = await w.app.send('wm_state');
  const appStateOpen = await w.app.state();
  const wmSurf = (appStateOpen.surfaces || []).find((s) => s.name === 'world_map');
  t.check('World Map opens on virtual desktop with presents >= 1',
    Boolean(wmSurf && wmSurf.visible && wmSurf.presents >= 1 && wmOpen.open === true),
    { wmSurf, open: wmOpen.open, perf: wmOpen.perf });

  // Sidebar search with Vietnamese diacritic folding + enable category 5 + Focus Star toggle/clear.
  await clickWmTarget(w.app, 'FocusSearch');
  await w.app.send('wm_type', { text: 'than dong' });
  const afterType = await w.app.send('wm_state');
  const hasLabel5 = (afterType.hits || []).some((h) => h.target === 'ToggleLabel(5)');
  const filteredOut17 = !(afterType.hits || []).some((h) => h.target === 'ToggleLabel(17)');
  t.check('sidebar search "than dong" filters to Phong Thần Đồng (label 5)',
    afterType.search_query === 'than dong' && hasLabel5 && filteredOut17,
    { q: afterType.search_query, hasLabel5, filteredOut17 });
  await clickWmTarget(w.app, 'ToggleLabel(5)');
  await clickWmTarget(w.app, 'ToggleFocusLabel(5)');
  const afterFocus = await w.app.send('wm_state');
  t.check('Focus Star pins label 5 in focused_label_ids',
    Array.isArray(afterFocus.focused_label_ids) && afterFocus.focused_label_ids.includes(5),
    { focused: afterFocus.focused_label_ids });
  await clickWmTarget(w.app, 'ClearFocusKeys');
  const afterClearFocus = await w.app.send('wm_state');
  t.check('ClearFocusKeys empties focused_label_ids',
    Array.isArray(afterClearFocus.focused_label_ids) && afterClearFocus.focused_label_ids.length === 0,
    { focused: afterClearFocus.focused_label_ids });

  // Collapse & expand sidebar; verify outer Active-Categories Rail keeps Focus Star accessible when collapsed!
  await clickWmTarget(w.app, 'ToggleSidebar');
  const collapsed = await w.app.send('wm_state');
  const railStarWhileCollapsed = (collapsed.hits || []).some((h) => h.target === 'ToggleFocusLabel(5)');
  t.check('ToggleSidebar collapses left pin sidebar and keeps outer Focus Star rail visible',
    collapsed.sidebar_collapsed === true && railStarWhileCollapsed,
    { collapsed: collapsed.sidebar_collapsed, railStarWhileCollapsed });
  await clickWmTarget(w.app, 'ToggleSidebar');
  const expanded = await w.app.send('wm_state');
  t.check('ToggleSidebar re-expands left pin sidebar', expanded.sidebar_collapsed === false, expanded);

  // Toggle Waypoints button in bottom-left dock.
  await clickWmTarget(w.app, 'ToggleWaypoints');
  const wpOff = await w.app.send('wm_state');
  t.check('ToggleWaypoints turns waypoints off', wpOff.show_waypoints === false, wpOff);
  await clickWmTarget(w.app, 'ToggleWaypoints');
  const wpOn = await w.app.send('wm_state');
  t.check('ToggleWaypoints turns waypoints back on', wpOn.show_waypoints === true, wpOn);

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

  // Switch to another map (Enkanomiya, map 7) via HoYoLAB-style Region Switcher popup -> Recenter returns to Map 2.
  await clickWmTarget(w.app, 'ToggleRegionPicker');
  const pickerOpen = await w.app.send('wm_state');
  t.check('ToggleRegionPicker opens nation & sub-map switcher popup',
    pickerOpen.region_picker_open === true && (pickerOpen.hits || []).some((h) => h.target === 'SelectMap(7)'),
    { region_picker_open: pickerOpen.region_picker_open });
  await clickWmTarget(w.app, 'SelectMap(7)');
  const onMap7 = await waitUntil(async () => {
    const st = await w.app.send('wm_state');
    return st.viewed_map_id === 7 && (st.hits || []).some((h) => h.target === 'CenterPlayer') ? st : null;
  }, 5000, 80);
  t.check('switching to another map (7) shows Recenter pill to return to player map', Boolean(onMap7), {
    viewed: onMap7?.viewed_map_id,
    follow: onMap7?.follow_player,
  });
  await clickWmTarget(w.app, 'CenterPlayer');
  const backOnMap2 = await waitUntil(async () => {
    const st = await w.app.send('wm_state');
    return st.viewed_map_id === 2 && st.follow_player === true ? st : null;
  }, 5000, 80);
  t.check('clicking Recenter on map 7 switches back to player map 2 with follow_player=true', Boolean(backOnMap2), {
    viewed: backOnMap2?.viewed_map_id,
    follow: backOnMap2?.follow_player,
  });

  // Save & delete a filter preset via the sidebar `×` button.
  await clickWmTarget(w.app, 'SavePreset');
  const withPreset = await waitUntil(async () => {
    const st = await w.app.send('wm_state');
    return (st.hits || []).some((h) => h.target.startsWith('DeletePreset(')) ? st : null;
  }, 4000, 80);
  t.check('SavePreset creates deletable preset chip with DeletePreset hit', Boolean(withPreset));
  if (withPreset) {
    const delHit = withPreset.hits.find((h) => h.target.startsWith('DeletePreset('));
    await clickWmTarget(w.app, delHit.target);
    const afterDelPreset = await waitUntil(async () => {
      const st = await w.app.send('wm_state');
      return !(st.hits || []).some((h) => h.target === delHit.target) ? st : null;
    }, 4000, 80);
    t.check('DeletePreset removes saved preset cleanly', Boolean(afterDelPreset));
  }

  // Right-click on empty map opens Web Map-style manual location context menu, and clicking empty canvas closes it.
  await w.app.send('wm_rclick', { x: 900, y: 200 });
  const ctxOpen = await w.app.send('wm_state');
  const hasCtxSet = (ctxOpen.hits || []).some((h) => h.target === 'CtxSetManual { lock_floor: false }');
  t.check('right-click on empty map opens manual location context menu',
    ctxOpen.context_menu_open === true && hasCtxSet,
    { context_menu_open: ctxOpen.context_menu_open, hasCtxSet });
  await w.app.send('wm_click', { x: 980, y: 120 });
  const ctxClosed = await w.app.send('wm_state');
  t.check('clicking outside context menu closes it cleanly', ctxClosed.context_menu_open === false);

  // Wait for pin 900101 hit region, quick-mark pin 900202 via right-click, then unmark it,
  // and open Pin Inspector Drawer on pin 900101.
  const hasPinHit = await waitUntil(async () => {
    const st = await w.app.send('wm_state');
    return (st.hits || []).some((h) => h.target === `PinHit("${SEED_PIN_ID}")`) ? st : null;
  }, 8000, 100);
  t.check('pin 900101 rendered with clickable hit region after sidebar toggle', Boolean(hasPinHit), {
    pinHits: (afterCenter.hits || []).filter((h) => h.target.startsWith('PinHit')).map((h) => h.target),
  });
  // Ensure synthetic baseline POST's 10s mark_client_poll window expires so offline journal ops run.
  const offlineReady = await waitUntil(async () => {
    const r = await localHttp(w.app.port, 'GET', '/local_sync').catch(() => null);
    return r && r.status === 200 && r.body.mode === 'no_browser_local' ? r.body : null;
  }, 15000, 200);
  t.check('app is in no_browser_local mode before offline pin marks', Boolean(offlineReady), offlineReady);

  // Right-click quick-mark pin 900202, then open Pin Inspector Drawer on pin 900101.
  const pin202 = (hasPinHit?.hits || []).find((h) => h.target === 'PinHit("900202")');
  if (pin202) {
    await w.app.send('wm_rclick', { x: pin202.x + pin202.w * 0.5, y: pin202.y + pin202.h * 0.5 });
    const afterRclick = await localHttp(w.app.port, 'GET', '/local_sync');
    t.check('right-click on pin 900202 quick-marks it into SyncJournalStore',
      afterRclick.status === 200 && Number(afterRclick.body.pending_ops || 0) >= 1,
      afterRclick.body);
  }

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

  // Floating Target Lock Pill unlocks the locked target cleanly, then Alt+E re-locks live on map.
  const withLockPill = await waitUntil(async () => {
    const st = await w.app.send('wm_state');
    return (st.hits || []).some((h) => h.target === 'UnlockTarget') ? st : null;
  }, 5000, 80);
  t.check('floating Target Lock Pill appears when pin is locked', Boolean(withLockPill), {
    target_id: withPinDrawer.target_id,
    target_display_name: withPinDrawer.target_display_name,
  });
  await clickWmTarget(w.app, 'UnlockTarget');
  const afterPillUnlock = await w.app.state();
  t.check('Target Lock Pill Unlock clears locked target',
    !String(afterPillUnlock?.nav?.user_locked_id || ''),
    { nav: afterPillUnlock?.nav });
  await w.app.press('alt+e');
  const afterAltE = await waitUntil(async () => {
    const st = await w.app.send('wm_state');
    return st.target_id ? st : null;
  }, 5000, 80);
  const appAfterAltE = await w.app.state();
  t.check('Alt+E locks pin live and updates World Map target pill',
    Boolean(afterAltE && afterAltE.target_display_name && String(appAfterAltE?.nav?.user_locked_id || '')),
    { target_id: afterAltE?.target_id, display: afterAltE?.target_display_name, nav: appAfterAltE?.nav });

  // Manual Pick mode sets manual location on canvas click.
  await clickWmTarget(w.app, 'ToggleManualPick');
  const pickArmed = await w.app.send('wm_state');
  t.check('ToggleManualPick arms manual location pick mode', pickArmed.manual_pick_mode === true);
  await w.app.send('wm_click', { x: 640, y: 390 });
  const pickDone = await w.app.send('wm_state');
  t.check('clicking canvas in manual pick mode anchors location and disarms pick mode',
    pickDone.manual_pick_mode === false,
    { manual_pick_mode: pickDone.manual_pick_mode, center_wx: pickDone.center_wx });

  // Check render frame time stays responsive in headless sim.
  const p90 = Number(pickDone.perf?.paint_ms_p90 ?? pickDone.perf?.last_paint_ms ?? 0);
  t.check('World Map paint_ms_p90 stays responsive (< 250 ms in sim)',
    Number.isFinite(p90) && p90 < 250,
    { paint_ms_p90: p90, perf: pickDone.perf });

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

  // Open Native Routes Drawer (pin 900101 is unmarked & visible), build a TSP route from visible pins,
  // toggle Auto-Pass/Auto-Detour, verify it appears in Library & activates, then 2-click delete it.
  await clickWmTarget(w.app, 'ToggleRoutesDrawer');
  const stRoutesOpen = await w.app.send('wm_state');
  t.check('Routes drawer opens from top-right Routes pill',
    stRoutesOpen.right_drawer === 'routes_library' || stRoutesOpen.right_drawer === 'routes_community',
    { drawer: stRoutesOpen.right_drawer });
  if (stRoutesOpen.right_drawer !== 'routes_library') {
    await clickWmTarget(w.app, 'RoutesTab(Library)');
  }
  const stLib = await w.app.send('wm_state');
  t.check('Routes Library tab renders BuildTspFromVisiblePins button',
    stLib.right_drawer === 'routes_library'
    && (stLib.hits || []).some((h) => h.target === 'BuildTspFromVisiblePins'),
    { drawer: stLib.right_drawer });
  await clickWmTarget(w.app, 'BuildTspFromVisiblePins');
  const afterTsp = await waitUntil(async () => {
    const st = await w.app.send('wm_state');
    return (st.hits || []).some((h) => h.target.startsWith('DeleteSavedRoute(')) ? st : null;
  }, 5000, 80);
  t.check('BuildTspFromVisiblePins creates and activates saved route in Library', Boolean(afterTsp));
  await clickWmTarget(w.app, 'ToggleRouteSectionsDrawer');
  const secDrawerOpen = await w.app.send('wm_state');
  t.check('Route bar S{n} button opens Web-style Section Picker drawer',
    secDrawerOpen.right_drawer === 'route_sections',
    { drawer: secDrawerOpen.right_drawer });
  await clickWmTarget(w.app, 'FocusActiveRouteSection');
  await clickWmTarget(w.app, 'ToggleRoutesDrawer');
  await clickWmTarget(w.app, 'ToggleRouteAutoPass');
  await clickWmTarget(w.app, 'ToggleRouteAutoDetour');
  if (afterTsp) {
    const delHit = afterTsp.hits.find((h) => h.target.startsWith('DeleteSavedRoute('));
    await clickWmTarget(w.app, delHit.target);
    await clickWmTarget(w.app, delHit.target);
    const afterDelRoute = await waitUntil(async () => {
      const st = await w.app.send('wm_state');
      return !(st.hits || []).some((h) => h.target === delHit.target) ? st : null;
    }, 5000, 80);
    t.check('2-click DeleteSavedRoute removes built route from Library', Boolean(afterDelRoute));
  }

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
