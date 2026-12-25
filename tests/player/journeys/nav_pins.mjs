import { CHESTS, bearing, compass, metresTo, startAtChests, turn, untilReads, untilTargeted, walkIntoView, zoomIn } from '../lib/pins.mjs';
import { untilLeadsTo, untilRead, walk } from '../lib/routes.mjs';

export const id = 'nav-pins';
export const title = 'Bật lọc rương trên web rồi đi: HUD chỉ đúng rương, đúng số mét, đúng hướng; Alt+E đổi rương, Alt+F2 bỏ khóa';
export const covers = ['hotkey:nav_next', 'hotkey:nav_unlock', 'callback:on_nearby_pins', 'route:POST /nearby_pins',
  'event:TARGET_LOCK_UPDATED', 'event:NAV_TARGET_UPDATED'];
export const world = { session: 'sess_20261127_011306' };

export async function run(w, t) {
  const { app } = w;
  await walkIntoView(w, 97, 110);
  t.check('without a filter the HUD says to switch one on', await untilReads(app, 'nav_hud', 'Bật bộ lọc rương'), await app.read('nav_hud'));

  t.check('the HUD leads to a chest right after the filter is switched on, without a step', await startAtChests(w));
  await leads(w, t, CHESTS.shipment, 'the nearest chest');
  t.check('the HUD names the pin type', await untilReads(app, 'nav_hud', 'Rương Thường'), await app.read('nav_hud'));
  await zoomIn(w);
  await untilTargeted(w, CHESTS.shipment, false);
  await t.photo('nearest');

  // Alt+E locks the chest shown, once more takes the next one.
  await press(w, t, 'alt+e', 'Đã khóa dẫn đường');
  await untilTargeted(w, CHESTS.shipment, true);
  await press(w, t, 'alt+e', 'Đã khóa dẫn đường');
  await leads(w, t, CHESTS.containers, 'the next chest');
  const marker = await untilTargeted(w, CHESTS.containers, true);
  t.check('the web map names the locked pin', /Rương Thường/.test(marker.pill), marker);
  await t.photo('locked');

  // Alt+F2 goes back to the nearest one.
  const since = app.mark();
  await press(w, t, 'alt+f2', 'Đã bỏ khóa mục tiêu');
  await app.waitEvent((e) => e.ev === 'sound', 1500, 'the unlock beep', since);
  await leads(w, t, CHESTS.shipment, 'the nearest chest again');
  t.check('the web map lets go of the pin too', !(await untilTargeted(w, CHESTS.shipment, false)).pill);
  await press(w, t, 'alt+f2', 'Không có ghim nào đang khóa');

  // Walk to the far one: the metres fall on the way.
  await press(w, t, 'alt+e', 'Đã khóa dẫn đường');
  await press(w, t, 'alt+e', 'Đã khóa dẫn đường');
  const done = app.mark();
  await app.play(111, 171);
  const seen = [];
  while (!app.events.slice(done).some((e) => e.ev === 'play_done')) {
    const m = (await app.read('nav_hud')).match(/(\d+)\s?m/);
    if (m && Number(m[1]) !== seen.at(-1)) seen.push(Number(m[1]));
  }
  seen.push(await untilLeadsTo(app, '')); // where the walk ended
  t.check('the metres fall while walking up to the chest', seen.length >= 6 && seen[0] > 38 && seen.at(-1) < 18
    && seen.every((m, i) => !i || m <= seen[i - 1] + 3), seen);
  await leads(w, t, CHESTS.containers, 'the locked chest after the walk');
  await untilRead(app, 'nav_hud', /Hiding behind containers/i, 6000, 'the hint for the chest once near it');
  await t.photo('near');

  // The camera turned right round on the last stretch: the compass turns with it.
  await walk(app, 172, 200);
  await leads(w, t, CHESTS.containers, 'the locked chest with it at the back');
}

/** The HUD leads to `pin`: its metres and compass agree with where player and pin are on the web map. */
async function leads(w, t, pin, what) {
  // Both are read again until they agree: on a busy machine the page can trail the game by seconds.
  let m, player, real;
  for (const end = Date.now() + 5000; ;) {
    m = await untilLeadsTo(w.app, '', 3000);
    ({ player } = await w.web());
    real = metresTo(player, pin);
    if (Math.abs(m - real) <= 1.5 || Date.now() > end) break;
  }
  t.check(`the HUD shows the metres to ${what}`, Math.abs(m - real) <= 1.5, { shown: m, real });
  let seen, want;
  for (const end = Date.now() + 5000; ;) {
    seen = await compass(w, t.dir);
    want = bearing((await w.web()).player, pin);
    if (turn(seen.degrees, want) <= 15 || Date.now() > end) break;
  }
  t.check(`the compass points to ${what}`, turn(seen.degrees, want) <= 15, { seen, want });
}

/** Presses a hotkey: the game never gets it, and the HUD answers with a message. */
async function press(w, t, keys, message) {
  const key = await w.app.press(keys);
  t.check(`the game never sees ${keys}`, key.swallowed && key.up_swallowed, key);
  t.check(`${keys}: the HUD says "${message}"`, await untilReads(w.app, 'nav_hud', message), await w.app.read('nav_hud'));
}
