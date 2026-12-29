import { waitUntil } from '../lib/cdp.mjs';
import { click, clickAt, untilPage } from '../lib/pages.mjs';
import { closePopup, flip, locale, openConnected, switchLanguage, textOf, untilSurface, waitReq } from '../lib/popup.mjs';
import { untilReads, walkIntoView } from '../lib/pins.mjs';

export const id = 'popup-sound-language';
export const title = 'Âm thanh (bật/tắt, âm lượng, 4 loại âm báo, nút thử) và đổi ngôn ngữ: đổi ngay trên popup, HUD, thông báo và bản đồ web';
export const covers = ['popup:toggle-audio-enabled', 'popup:range-audio-volume', 'popup:btn-audio-test',
  'popup:audio-cue-map_sync', 'popup:audio-cue-pin_mark', 'popup:audio-cue-nav', 'popup:audio-cue-alerts',
  'route:POST /set_audio', 'route:POST /set_language',
  'callback:on_set_audio', 'callback:on_set_language', 'event:AUDIO_UPDATED', 'event:LANGUAGE_UPDATED'];
// Disable no_browser_fallback so Alt+Q with no browser emits the missing-browser Warning + Alerts cue
// instead of opening the built-in World Map (`state.rs:6524`).
export const world = {
  session: 'sess_20261127_011306',
  mapId: '2?shown_types=838,17,833',
  frames: 'full',
  config: { no_browser_fallback_enabled: false },
};

export async function run(w, t) {
  const { app } = w;
  const until = (name, pred, ms, what) => untilSurface(app, name, pred, ms, what);
  const play = async (from, to, speed = 1.5) => {
    const since = app.mark();
    await app.play(from, to, speed);
    await app.waitEvent((e) => e.ev === 'play_done', 20000, `the game reaching frame ${to}`, since);
    return app.events.slice(since);
  };
  const soundsSince = (since) => app.events.slice(since).filter((e) => e.ev === 'sound');

  await walkIntoView(w, 200, 220);
  await until('nav_hud', (o) => o && o.h > 100, 8000, 'the Mini-HUD with a target');

  // Visit 1: test button, volume slider, master mute OFF.
  let popup = await openConnected(w);
  let since = app.mark();
  let req = w.link.log.length;
  await click(popup, '#btn-audio-test');
  await waitReq(w, '/set_audio', req);
  const test1 = await app.waitEvent((e) => e.ev === 'sound', 2000, 'the test chime at 50%', since);
  t.check('test button plays a chime at default volume 50', test1.kind === 'success' && test1.volume === 50, test1);

  const slider = await popup.eval(`(() => { const r = document.querySelector('#range-audio-volume').getBoundingClientRect(); return { x: r.x, y: r.y + r.height / 2, w: r.width }; })()`);
  req = w.link.log.length;
  await clickAt(popup, Math.round(slider.x + slider.w * 0.8), Math.round(slider.y));
  await waitReq(w, '/set_audio', req);
  const newVol = Number(await popup.eval(`document.querySelector('#range-audio-volume').value`));
  t.check('moving the volume slider updates popup and config', newVol >= 65 && newVol <= 95
    && await textOf(popup, '#audio-volume-value') === `${newVol}%` && app.config().audio_volume === newVol,
    { newVol, label: await textOf(popup, '#audio-volume-value'), cfg: app.config().audio_volume });

  since = app.mark();
  await click(popup, '#btn-audio-test');
  const test2 = await app.waitEvent((e) => e.ev === 'sound', 2000, 'the test chime at new volume', since);
  t.check('test button plays at the new volume', test2.volume === newVol, { test2, newVol });

  req = w.link.log.length;
  await flip(popup, 'toggle-audio-enabled');
  await waitReq(w, '/set_audio', req);
  t.check('master audio toggle saves false', app.config().audio_enabled === false, app.config().audio_enabled);
  await closePopup(w);

  // With master audio OFF, locking a target in game produces no sound.
  since = app.mark();
  await app.press('alt+e');
  t.check('with sound off, Alt+E still locks the pin', await untilReads(app, 'nav_hud', 'Đã khóa dẫn đường'), await app.read('nav_hud'));
  t.check('with sound off, Alt+E makes no sound', !soundsSince(since).length, soundsSince(since));

  // Visit 2: master audio ON, verify all 4 cues give sounds in game.
  popup = await openConnected(w);
  req = w.link.log.length;
  await flip(popup, 'toggle-audio-enabled');
  await waitReq(w, '/set_audio', req);
  await closePopup(w);

  since = app.mark();
  await app.press('alt+f2');
  const navBeep = await app.waitEvent((e) => e.ev === 'sound', 2000, 'nav cue beep on unlock', since);
  t.check('nav cue plays when unlocking a target', navBeep.volume === newVol, navBeep);

  await app.desktop({ browser_open: false });
  since = app.mark();
  await app.press('alt+q');
  const alertBeep = await app.waitEvent((e) => e.ev === 'sound', 2000, 'alerts cue beep when browser missing', since);
  t.check('alerts cue plays on warning (quick-switch with no browser)', alertBeep.kind === 'warning' && alertBeep.volume === newVol, alertBeep);
  await app.desktop({ browser_open: true });

  since = app.mark();
  await app.press('alt+f');
  const markBeep = await app.waitEvent((e) => e.ev === 'sound', 4000, 'pin_mark cue beep on mark', since);
  t.check('pin_mark cue plays when marking a pin', Boolean(markBeep) && await waitUntil(() => w.account.markedIds(2).length > 0, 4000, 40), { markBeep, marked: w.account.markedIds(2) });

  const mOnToastSeq = (await app.state()).toast.seq;
  since = app.mark();
  await play(446, 464, 1.2);
  const mOnToast = await app.until((s) => s.toast.seq > mOnToastSeq && s.surfaces.some((f) => f.name === 'toast' && f.visible), 4000, 'M-map synced toast').catch(() => null);
  const mOn = app.events.slice(since);
  t.check('map_sync cue plays when opening M', mOn.some((e) => e.ev === 'sound' && e.kind === 'info') && Boolean(mOnToast), mOn);
  // Leave the big map before the next M-map check so the state machine always sees a fresh open.
  await play(200, 210, 1.5);
  await until('nav_hud', (o) => o, 4000, 'Mini-HUD back after first M-map check');

  // Visit 3: turn off all 4 cues and verify each stops its sound while the action still runs.
  popup = await openConnected(w);
  for (const cue of ['map_sync', 'pin_mark', 'nav', 'alerts']) {
    req = w.link.log.length;
    await click(popup, `#audio-cue-${cue}`);
    await waitReq(w, '/set_audio', req);
  }
  const cuesOff = app.config().audio_cues;
  t.check('disabling all 4 cues saves false for each', !cuesOff.map_sync && !cuesOff.pin_mark && !cuesOff.nav && !cuesOff.alerts, cuesOff);
  await closePopup(w);

  const mOffToastSeq = (await app.state()).toast.seq;
  since = app.mark();
  await play(446, 464, 1.2);
  const mOffToast = await app.until((s) => s.toast.seq > mOffToastSeq && s.surfaces.some((f) => f.name === 'toast' && f.visible), 4000, 'M-map synced toast without sound').catch(() => null);
  const mOff = app.events.slice(since);
  t.check('with map_sync cue off, opening M still shows the toast without a sound',
    Boolean(mOffToast) && !mOff.some((e) => e.ev === 'sound'), mOff);

  await play(200, 210, 1.5);
  await until('nav_hud', (o) => o, 4000, 'Mini-HUD back on minimap');

  since = app.mark();
  await app.press('alt+t');
  t.check('with pin_mark cue off, Alt+T unmarks without a sound',
    await waitUntil(() => w.account.markedIds(2).length === 0, 6000, 40) && !soundsSince(since).length,
    { marked: w.account.markedIds(2), sounds: soundsSince(since) });

  const alertToastSeq = (await app.state()).toast.seq;
  await app.desktop({ browser_open: false });
  since = app.mark();
  await app.press('alt+q');
  const alertToastOff = await app.until((s) => s.toast.seq > alertToastSeq && s.surfaces.some((f) => f.name === 'toast' && f.visible), 2500, 'warning toast without sound');
  t.check('with alerts cue off, warning toast shows without a sound',
    Boolean(alertToastOff) && !soundsSince(since).length,
    { alertToastOff, sounds: soundsSince(since) });
  await app.desktop({ browser_open: true });

  since = app.mark();
  await app.press('alt+e');
  t.check('with nav cue off, Alt+E locks without a sound',
    await untilReads(app, 'nav_hud', 'Đã khóa dẫn đường') && !soundsSince(since).length,
    { hud: await app.read('nav_hud'), sounds: soundsSince(since) });

  // Wait for the web map lock pill to appear in Vietnamese before switching language.
  const webBefore = await untilPage(w.page, `(() => {
    const btn = document.querySelector('#gh-manual-loc-btn');
    const cancel = document.querySelector('.gh-lock-pill-cancel');
    return btn && cancel && btn.textContent.includes('Đặt vị trí') && cancel.textContent.includes('Hủy')
      && { btn: btn.textContent.trim(), cancel: cancel.textContent.trim() };
  })()`, 4000, 'Vietnamese labels injected into the web map');
  t.check('web map injected labels start in Vietnamese', Boolean(webBefore), webBefore);

  // Visit 4: switch language VI -> EN; popup, web map, HUD and toast all change at once.
  popup = await openConnected(w);
  req = w.link.log.length;
  await switchLanguage(popup, 'en');
  await waitReq(w, '/set_language', req);
  t.check('switching to English updates the popup and config',
    await textOf(popup, '#tab-btn-control') === locale('en')['popup.tab.control'] && app.config().language === 'en',
    { tab: await textOf(popup, '#tab-btn-control'), cfg: app.config().language });

  const webEn = await untilPage(w.page, `(() => {
    const btn = document.querySelector('#gh-manual-loc-btn');
    const cancel = document.querySelector('.gh-lock-pill-cancel');
    return btn && cancel && btn.textContent.includes('Set location') && cancel.textContent.includes('Cancel')
      && { btn: btn.textContent.trim(), cancel: cancel.textContent.trim() };
  })()`, 3000, 'English labels on the web map');
  t.check('web map injected labels switch to English at once', Boolean(webEn), webEn);
  await closePopup(w);

  // In game: HUD flash and toast text are now in English.
  await app.press('alt+f2');
  t.check('in-game HUD switches to English', await untilReads(app, 'nav_hud', 'Target lock cleared'), await app.read('nav_hud'));
  await app.press('alt+x');
  t.check('in-game toast switches to English', await untilReads(app, 'toast', 'Mini-HUD hidden', 5000), await app.read('toast').catch((e) => e.message));

  // Switch to zh-hans and confirm web map injected label updates immediately too.
  popup = await openConnected(w);
  req = w.link.log.length;
  await switchLanguage(popup, 'zh-hans');
  await waitReq(w, '/set_language', req);
  const webZh = await untilPage(w.page, `(() => {
    const btn = document.querySelector('#gh-manual-loc-btn');
    return btn && btn.textContent.includes('设置位置') && btn.textContent.trim();
  })()`, 3000, 'Simplified Chinese label on the web map');
  t.check('switching to zh-hans updates popup and web map labels at once', Boolean(webZh) && app.config().language === 'zh-hans', { webZh, cfg: app.config().language });
  t.check('no script error in the popup', !popup.errors.length, popup.errors);
}
