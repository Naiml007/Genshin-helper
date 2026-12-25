import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { plain } from '../lib/app.mjs';
import { waitUntil } from '../lib/cdp.mjs';
import { click, pickFiles, untilPage } from '../lib/pages.mjs';
import { closePopup, flip, openConnected, pick, untilSurface, waitReq } from '../lib/popup.mjs';
import { walkIntoView } from '../lib/pins.mjs';

export const id = 'popup-map-settings';
export const title = 'Tắt bật đồng bộ khi mở map, bám minimap, giao diện gọn, cỡ thẻ ảnh, kiểu lớp phủ trên bản đồ game: có tác dụng ngay';
export const covers = ['popup:toggle-auto-sync', 'popup:toggle-minimap-tracking', 'popup:toggle-compact-ui', 'popup:select-hud-guide-zoom',
  'popup:select-mmap-overlay-mode', 'popup:btn-route-import', 'popup:input-route-file', 'popup:btn-route-clear',
  'route:POST /set_auto_sync', 'route:POST /set_minimap_tracking', 'callback:on_auto_sync_change', 'callback:on_set_minimap_tracking'];
// Snezhnaya: walk, the player opens the big map at frame 451.
export const world = { session: 'sess_20261127_011306', mapId: '2?shown_types=838,17,833', frames: 'full' };

const ROUTE = { format: 'genshin-helper-route', version: 1, title: 'Frozen Loop', description: '', map_id: 2, source: { provider: 'manual' },
  sections: [{ title: 'One', stops: [{ id: 'a', type: 'collect', name: 'Red Chest', map_id: 2, lat: -7150, lng: -5050 }, { id: 'b', type: 'collect', name: 'Blue Chest', map_id: 2, lat: -7000, lng: -4900 }] }] };

export async function run(w, t) {
  const { app } = w;
  let popup;
  const until = (name, pred, ms, what) => untilSurface(app, name, pred, ms, what);
  const visit = async (change) => { popup = await openConnected(w); await change(); await closePopup(w); };
  /** Plays a stretch; returns what the player saw and heard during it. */
  const play = async (from, to, speed = 1) => {
    const since = app.mark();
    await app.play(from, to, speed);
    await app.waitEvent((e) => e.ev === 'play_done', 20000, `the game reaching frame ${to}`, since);
    return app.events.slice(since).map((e) => `${e.ev} ${e.surface || e.kind || ''}`.trim());
  };

  await walkIntoView(w, 200, 220);
  const hud = await until('nav_hud', (o) => o && o.h > 100, 8000, 'the Mini-HUD with a target');

  // How large the guide picture opens with Alt + H.
  let small = hud;
  for (const mode of ['compact', 'large']) {
    await visit(async () => {
      const req = w.link.log.length;
      await pick(popup, '#select-hud-guide-zoom', mode);
      await waitReq(w, '/set_nav_hud', req);
    });
    await app.press('alt+h');
    const card = await until('nav_hud', (o) => o && (mode === 'compact' ? o.h > hud.h * 1.5 : o.w > small.w * 1.4), 8000, `the ${mode} guide card`);
    if (mode === 'compact') small = card;
    await app.press('alt+h');
    await until('nav_hud', (o) => o && o.h < hud.h * 1.4, 4000, `the ${mode} guide card closing after one more press`);
  }

  // Minimap tracking off + compact layout of the web map (verified in one popup visit).
  const panel = () => w.page.eval(`(() => { const r = document.querySelector('.filter-panel').getBoundingClientRect(); return Math.min(r.right, innerWidth) - Math.max(r.left, 0); })()`);
  const wide = await panel();
  await visit(async () => {
    const req = w.link.log.length;
    await flip(popup, 'toggle-minimap-tracking');
    await waitReq(w, '/set_minimap_tracking', req);
    await until('nav_hud', (o) => !o, 2000, 'the Mini-HUD going away without tracking');

    await flip(popup, 'toggle-compact-ui');
    t.check('the compact layout tucks the filter panel away', await waitUntil(async () => await panel() < wide / 3, 3000), { wide, now: await panel() });
    await t.photo('compact');
    await flip(popup, 'toggle-compact-ui');
    t.check('and brings it back', await waitUntil(async () => await panel() > wide - 5, 3000), { wide, now: await panel() });
  });

  const still = (await w.web()).player;
  await play(262, 282, 2);
  const later = (await w.web()).player;
  t.check('without tracking the arrow on the web map stops', !later || Math.hypot(later.lat - still.lat, later.lng - still.lng) < 1, { still, later });

  // Re-enable minimap tracking and turn auto-sync off in the same visit.
  await visit(async () => {
    const req = w.link.log.length;
    await flip(popup, 'toggle-minimap-tracking');
    await waitReq(w, '/set_minimap_tracking', req);
    const req2 = w.link.log.length;
    await flip(popup, 'toggle-auto-sync');
    await waitReq(w, '/set_auto_sync', req2);
  });
  await until('nav_hud', (o) => o, 4000, 'the Mini-HUD after tracking was switched on');
  await app.play(295, 330, 1.5);
  await w.untilWeb((s) => s.player && Math.hypot(s.player.lat - still.lat, s.player.lng - still.lng) > 5 && s, 6000, 'the arrow walking on');

  // Opening the big map (M): frames 440..470 give enough minimap frames to reset M-map before 451.
  let seen = await play(440, 460, 1.5);
  t.check('with auto sync off, opening the big map does nothing', !seen.some((e) => /sound|shown toast/.test(e)), seen);

  const file = join(app.home, 'frozen.ghroute.json');
  writeFileSync(file, JSON.stringify(ROUTE));
  await visit(async () => {
    const req = w.link.log.length;
    await flip(popup, 'toggle-auto-sync');
    await waitReq(w, '/set_auto_sync', req);
    await click(popup, '#tab-btn-tools');
    await click(popup, '#btn-route-import');
    await pickFiles(popup, '#input-route-file', [file]);
    await untilPage(popup, `/Frozen Loop.*0\\/2/.test(document.querySelector('#route-status-text').textContent)`, 3000, 'the route in the popup');
  });
  const toastSeqBefore = (await app.state()).toast.seq;
  const syncSince = app.mark();
  seen = await play(440, 470, 1.5);
  // The synced toast comes back from the web page over POST /feedback, so allow it to land after play_done.
  const syncToast = await app.until((s) => s.toast.seq > toastSeqBefore && s.surfaces.some((f) => f.name === 'toast' && f.visible), 3000, 'auto-sync toast').catch(() => null);
  t.check('with auto sync on it beeps and names the region again', seen.includes('sound info') && Boolean(syncToast), { seen, syncToast: Boolean(syncToast) });
  t.check('a route draws its guide on the big map', seen.includes('shown mmap_guide'), seen);
  const full = await until('mmap_guide', (o) => o, 1500, 'full guide visible');
  t.check('the full guide names the route', await waitUntil(async () =>
    plain(await app.read('mmap_guide')).includes('frozen loop'), 1500, 60), await app.read('mmap_guide'));
  await t.photo('full_guide');

  await visit(async () => {
    await click(popup, '#tab-btn-tools');
    const req = w.link.log.length;
    await pick(popup, '#select-mmap-overlay-mode', 'minimal');
    await waitReq(w, '/set_nav_hud', req);
  });
  const minSince = app.mark();
  await app.play(440, 470, 1.5);
  const minGuide = await app.waitEvent((e) => e.ev === 'shown' && e.surface === 'mmap_guide', 8000, 'arrow-only guide shown', minSince).catch(() => null);
  const arrow = await until('mmap_guide', (o) => o && o.w < full.w / 2, 6000, 'arrow without a card');
  seen = app.events.slice(minSince).map((e) => `${e.ev} ${e.surface || e.kind || ''}`.trim());
  t.check('"arrow only" leaves the card out', Boolean(minGuide) && arrow.w < full.w / 2, { seen, full, arrow });
  await app.send('hold');

  await visit(async () => {
    await click(popup, '#tab-btn-tools');
    const req = w.link.log.length;
    await pick(popup, '#select-mmap-overlay-mode', 'off');
    await waitReq(w, '/set_nav_hud', req);
  });
  seen = await play(440, 460, 1.5);
  t.check('"off" keeps the big map clean', !seen.includes('shown mmap_guide') && seen.includes('sound info'), seen);

  popup = await openConnected(w);
  const saved = await popup.eval(`[...document.querySelectorAll('#toggle-auto-sync, #toggle-minimap-tracking, #select-hud-guide-zoom, #toggle-compact-ui, #select-mmap-overlay-mode')]
    .map((e) => (e.type === 'checkbox' ? e.checked : e.value)).join()`);
  t.check('the popup shows the chosen settings again', saved === 'true,true,large,false,off', saved);
  const { auto_sync_m, minimap_tracking, nav_hud_guide_zoom_mode, mmap_overlay_mode } = app.config();
  t.check('the settings file holds the same', [auto_sync_m, minimap_tracking, nav_hud_guide_zoom_mode, mmap_overlay_mode].join() === 'true,true,large,off', app.config());
  await click(popup, '#tab-btn-tools');
  await click(popup, '#btn-route-clear');
  await untilPage(popup, `!document.querySelector('#route-status-text').textContent.includes('Frozen Loop')`, 3000, 'the stopped route leaving the popup');
  t.check('stopping the route ends it in the app', await waitUntil(async () => (await app.http('GET', '/route')).body.active === false, 1500, 60), (await app.http('GET', '/route')).body);
  t.check('no script error in the popup', !popup.errors.length, popup.errors);
}
