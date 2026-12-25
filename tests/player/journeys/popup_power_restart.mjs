import { basename } from 'node:path';
import { App } from '../lib/app.mjs';
import { waitUntil } from '../lib/cdp.mjs';
import { click, clickAt, untilPage } from '../lib/pages.mjs';
import { closePopup, flip, locale, openConnected, photographPopup, textOf, untilSurface, waitReq } from '../lib/popup.mjs';
import { walkIntoView } from '../lib/pins.mjs';

export const id = 'popup-power-restart';
export const title = 'Tạm nghỉ 0% (Standby), bật lại, tắt hẳn rồi mở lại app: lớp phủ và phím tắt dừng/chạy đúng, tiện ích tự nối lại và giữ cài đặt';
export const covers = ['popup:btn-power-standby', 'popup:btn-power-toggle', 'popup:btn-hard-quit',
  'route:POST /set_engine_state', 'route:POST /shutdown',
  'callback:on_engine_state_change', 'callback:on_shutdown',
  'event:ENGINE_STATE_UPDATED', 'event:SHUTDOWN'];
export const world = { session: 'sess_20261127_011306', mapId: '2?shown_types=838,17,833' };

const badgeText = async (w) => {
  const worker = await waitUntil(() => w.chrome.worker(), 5000);
  return worker.eval('chrome.action.getBadgeText({})');
};

export async function run(w, t) {
  let { app } = w;
  const vi = locale('vi');
  const until = (name, pred, ms, what) => untilSurface(app, name, pred, ms, what);

  await walkIntoView(w, 200, 220);
  await until('nav_hud', (o) => o, 8000, 'the Mini-HUD');

  // Change two persistent settings (radar ON, audio OFF) so restart persistence and standby hiding both prove out.
  let popup = await openConnected(w);
  let req = w.link.log.length;
  await flip(popup, 'toggle-radar-enabled');
  await waitReq(w, '/set_radar', req);
  req = w.link.log.length;
  await flip(popup, 'toggle-audio-enabled');
  await waitReq(w, '/set_audio', req);
  await closePopup(w);
  await until('radar', (o) => o, 6000, 'the Radar overlay');

  // Standby: overlays vanish and hotkeys do nothing.
  popup = await openConnected(w);
  req = w.link.log.length;
  await click(popup, '#btn-power-standby');
  await waitReq(w, '/set_engine_state', req);
  const standbyUi = await untilPage(popup,
    `document.querySelector('#status-pill').classList.contains('is-standby') && document.querySelector('#status-text').textContent.trim() === ${JSON.stringify(vi['popup.status.standby'])}`,
    3000, 'popup showing Standby');
  t.check('standby updates popup status and badge to ZZZ', standbyUi && await waitUntil(async () => await badgeText(w) === 'ZZZ', 2000, 40),
    { status: await textOf(popup, '#status-text'), badge: await badgeText(w) });
  await photographPopup(popup, t.dir, 'standby');
  await closePopup(w);

  await until('nav_hud', (o) => !o, 2000, 'Mini-HUD hiding on standby');
  await until('radar', (o) => !o, 2000, 'Radar hiding on standby');
  const stStandby = await app.state();
  t.check('standby pauses engine and hides overlays', stStandby.engine_active === false
    && !stStandby.surfaces.some((s) => (s.name === 'nav_hud' || s.name === 'radar') && s.visible),
    { active: stStandby.engine_active, surfaces: stStandby.surfaces });

  const sinceStandby = app.mark();
  const k1 = await app.press('alt+x');
  const k2 = await app.press('alt+e');
  t.check('hotkeys do nothing during standby', !k1.swallowed && !k2.swallowed
    && !app.events.slice(sinceStandby).some((e) => e.ev === 'shown' || e.ev === 'sound'),
    { k1, k2, evs: app.events.slice(sinceStandby) });

  // Wake from standby (app is still running, so HTTP wake — never native host).
  popup = await openConnected(w);
  req = w.link.log.length;
  await click(popup, '#btn-power-toggle');
  await waitReq(w, '/set_engine_state', req);
  const wakeUi = await untilPage(popup,
    `document.querySelector('#status-pill').classList.contains('is-online') && document.querySelector('#status-text').textContent.trim() === ${JSON.stringify(vi['popup.status.active'])}`,
    3000, 'popup showing Active after wake');
  t.check('wake brings popup status and badge back to Active / ON', wakeUi && await waitUntil(async () => await badgeText(w) === 'ON', 2000, 40),
    { status: await textOf(popup, '#status-text'), badge: await badgeText(w) });
  await closePopup(w);

  await app.play(215, 230);
  const hudBack = await until('nav_hud', (o) => o, 5000, 'Mini-HUD returning after wake');
  const radarBack = await until('radar', (o) => o, 5000, 'Radar returning after wake');
  const wakeKey = await app.press('alt+e');
  t.check('overlays and hotkeys return within a few seconds after wake', Boolean(hudBack) && Boolean(radarBack) && wakeKey.swallowed,
    { hudBack: Boolean(hudBack), radarBack: Boolean(radarBack), wakeKey });

  // Hard quit (two-step inline confirmation); never click "Bật" while the app is off.
  popup = await openConnected(w);
  await click(popup, '#btn-hard-quit');
  t.check('first click on Quit asks for confirmation', await popup.eval(`document.querySelector('#btn-hard-quit').dataset.confirmArmed === '1'`));
  await click(popup, '#btn-hard-quit');

  const exited = await Promise.race([
    app.exited.then((code) => ({ exited: true, code })),
    new Promise((r) => setTimeout(() => r({ exited: false }), 8000)),
  ]);
  t.check('Quit stops the desktop app cleanly', exited.exited && exited.code === 0, exited);

  const offPopup = await untilPage(popup,
    `document.querySelector('#status-pill').classList.contains('is-offline')
      && document.querySelector('#status-text').textContent.trim() === ${JSON.stringify(vi['popup.status.offline'])}
      && document.querySelector('#btn-power-standby').disabled`,
    4000, 'popup showing Offline');
  // Known fault: extension/background.js:1260-1265,1375 flips connected=true/ON if a periodic page request hits the 750 ms shutdown drain.
  t.known('after quit, popup and badge show disconnected', offPopup && await waitUntil(async () => await badgeText(w) === 'OFF', 3000, 40),
    { status: await textOf(popup, '#status-text'), badge: await badgeText(w) });
  await photographPopup(popup, t.dir, 'offline');
  await closePopup(w);

  // Page shows disconnected when the player tries a desktop action on the map.
  await click(w.page, '#gh-manual-loc-btn');
  await untilPage(w.page, `document.querySelector('#gh-manual-loc-btn').classList.contains('is-active')`, 2000, 'manual pick mode active');
  const mapCenter = await w.page.eval(`(() => { const r = document.querySelector('.leaflet-container').getBoundingClientRect(); return { x: Math.round(r.x + r.width * 0.6), y: Math.round(r.y + r.height * 0.5) }; })()`);
  await clickAt(w.page, mapCenter.x, mapCenter.y);
  const pageDisconnected = await untilPage(w.page,
    `(() => { const el = document.querySelector('#gh-mini-toast'); return el && el.classList.contains('gh-toast-visible') && el.textContent.includes('Không thể đặt vị trí') && el.textContent.trim(); })()`,
    4000, 'disconnected error toast on the web map');
  t.check('web map reports disconnected after quit', Boolean(pageDisconnected), pageDisconnected);

  // Start the app again on the same home: the extension must reconnect by itself and keep settings.
  const { home, session } = app;
  const beforeRestart = (await w.web()).player;
  await app.close({ keepHome: true });
  app = await App.start({ session: basename(session), home });
  w.app = app;
  w.link.pointTo(app);

  const restartedAt = Date.now();
  let followedAt = null;
  // Walk repeatedly across 262..330 until the web map follows the new position (up to 25 s for the ~16 s backoff).
  for (let round = 0; round < 6 && !followedAt; round++) {
    const doneMark = app.mark();
    await app.play(262, 330, 1.5);
    const moved = await waitUntil(async () => {
      const p = (await w.web()).player;
      return p && Math.hypot(p.lat - beforeRestart.lat, p.lng - beforeRestart.lng) > 2 && p;
    }, 4800, 80);
    if (moved) {
      followedAt = Date.now();
      break;
    }
    await app.waitEvent((e) => e.ev === 'play_done', 6000, 'walk round', doneMark);
  }
  const followMs = followedAt ? followedAt - restartedAt : Date.now() - restartedAt;
  t.note('reconnectFollowMs', `${followMs} ms`);
  // Known fault: extension/background.js:1260-1265,1404-1410 skips ensurePolling() when HTTP 200 flips connected=true before the 2 s timer, stalling /poll up to 20 s.
  t.known('after a hard quit and restart, the web map resumes following within 5 s', Boolean(followedAt) && followMs < 5000, { followMs });
  t.check('the extension reconnects by itself and the web map follows again', Boolean(followedAt) && await badgeText(w) === 'ON',
    { followMs, badge: await badgeText(w), before: beforeRestart, after: (await w.web()).player });

  // Popup reconnects and shows saved settings (radar ON, audio OFF).
  popup = await openConnected(w);
  const kept = await popup.eval(`({
    online: document.querySelector('#status-pill').classList.contains('is-online'),
    radar: document.querySelector('#toggle-radar-enabled').checked,
    audio: document.querySelector('#toggle-audio-enabled').checked,
  })`);
  const cfg = app.config();
  t.check('after restart, popup is online and previous settings are kept',
    kept.online && kept.radar === true && kept.audio === false && cfg.radar_enabled === true && cfg.audio_enabled === false,
    { kept, cfg: { radar_enabled: cfg.radar_enabled, audio_enabled: cfg.audio_enabled } });
  t.check('no script error in the popup', !popup.errors.length, popup.errors);
}
