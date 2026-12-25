import { waitUntil } from '../lib/cdp.mjs';

export const id = 'press-m';
export const title = 'Đang đi thì bấm M: nghe bíp, thấy thông báo tên vùng, web map nhảy tới đúng chỗ';
export const covers = ['play:open_map', 'overlay:GenshinHelperHudToast', 'callback:on_action_feedback', 'route:POST /action_feedback'];
// Snezhnaya: walk, press M at frame 451, close it at 487.
export const world = { session: 'sess_20261127_011306' };

const OPENED = 451;
const HERE = { lat: -7144, lng: -5063 };

export async function run(w, t) {
  await w.app.play(400, 430);
  const walking = await w.untilWeb((s) => s.player && s, 15000, 'the player arrow');
  t.check('the arrow is on Teyvat', walking.player.map_id === 2, walking.player);
  await w.app.play(431, 485);
  await w.app.until((s) => s.frame >= OPENED - 2, 15000, 'the moment M is pressed');
  const since = w.app.mark();
  const pressed = Date.now();

  const sound = await w.app.waitEvent((e) => e.ev === 'sound', 4000, 'the sync beep', since);
  t.note('beep after', `${Date.now() - pressed} ms`);
  t.check('the sync beep', sound.kind === 'info', sound);
  await w.app.waitEvent((e) => e.ev === 'shown' && e.surface === 'toast', 5000, 'the toast', since);
  t.note('toast after', `${Date.now() - pressed} ms`);
  // The app beeps on its own as soon as it reads the map. Waiting for the web page to answer first
  // still beeps, only later, and that is the delay players complained about.
  const answer = waitUntil(() => w.link.requests('/action_feedback').find((r) => r.t > pressed), 2000, 40);
  const toast = await w.app.until((s) => /Snezhnaya/.test(s.toast?.subtitle || '') && s.toast, 1500, 'region in toast');
  const seen = await waitUntil(async () => {
    const text = await w.app.read('toast');
    return /Snezhnaya/i.test(text) && text;
  }, 1500, 40);
  const feedback = await answer;
  t.check('it beeps before the web page has answered', feedback && sound.at <= feedback.t, { beep: sound.at - pressed, web: feedback && feedback.t - pressed });
  t.check('the Mini-HUD leaves the big map alone', !(await w.app.state()).surfaces.find((s) => s.name === 'nav_hud').visible);

  t.check('the toast names the region', /Snezhnaya/.test(toast.subtitle || ''), toast);
  t.check('the region is readable on screen', /Snezhnaya/i.test(seen), seen);

  const web = await w.untilWeb((s) => Math.hypot(s.center.lat - HERE.lat, s.center.lng - HERE.lng) < 15 && s, 4000, 'the web map centred on the player');
  t.check('the web map shows Teyvat', web.mapId === 2, web.mapId);
  await w.app.waitEvent((e) => e.ev === 'play_done', 10000, 'the end of the clip', since);
  t.check('it beeps once per opening', w.app.events.slice(since).filter((e) => e.ev === 'sound').length === 1, w.app.events.slice(since));
}
