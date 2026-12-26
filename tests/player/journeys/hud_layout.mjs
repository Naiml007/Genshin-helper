import { altDrag, overlay, restartApp, startAtChests, untilReads, walkIntoView } from '../lib/pins.mjs';
import { waitUntil } from '../lib/cdp.mjs';
import { untilLeadsTo, untilRead, walk } from '../lib/routes.mjs';

export const id = 'hud-layout';
export const title = 'Alt+X ẩn/hiện HUD, Alt+F3 kéo và lăn chuột chỉnh HUD, Esc thoát chỉnh; mở lại app HUD vẫn ở chỗ mới';
export const covers = ['hotkey:nav_toggle', 'hotkey:nav_layout', 'hotkey:edit_mode_cancel'];
export const world = { session: 'sess_20261127_011306' };

export async function run(w, t) {
  let { app } = w;
  const hud = () => overlay(app, 'nav_hud');
  const untilSame = (placed) => waitUntil(async () => same(await hud(), placed), 5000, 80);
  const press = async (keys) => {
    const key = await app.press(keys);
    t.check(`the game never sees ${keys}`, key.swallowed && key.up_swallowed, key);
  };
  const says = async (surface, message) => t.check(`it says "${message}"`, await untilReads(app, surface, message), await app.read(surface).catch((e) => e.message));

  // Off and on with nothing to lead to, then with a chest near.
  await walkIntoView(w, 97, 110);
  await untilRead(app, 'nav_hud', /HoYoLAB/, 5000, 'the hint to switch on a filter');
  await toggle('with nothing to lead to');
  await startAtChests(w);
  await toggle('with a chest near', async () => {
    const seen = app.mark();
    await walk(app, 111, 132);
    t.check('the HUD stays off while walking', !app.events.slice(seen).some((e) => e.ev === 'shown' && e.surface === 'nav_hud'), app.events.slice(seen));
    await walk(app, 97, 110);
  });
  t.check('it still leads to the chest', Math.abs(await untilLeadsTo(app, '') - 16) <= 2);

  // Move and resize.
  const old = await hud();
  await press('alt+f3');
  await says('nav_hud', 'Alt + kéo: dời • Lăn: cỡ 100% • Alt + F3: xong');
  await altDrag(app, { x: old.x + 200, y: old.y + 30 }, { x: old.x + 1000, y: old.y + 430 });
  t.check('the HUD goes where it is dragged', await waitUntil(async () => near(await hud(), old, 800, 400), 1500, 40), { old, now: await hud() });
  for (let i = 0; i < 4; i++) await app.mouse(old.x + 1000, old.y + 430, 'wheel', 120);
  await says('nav_hud', 'Lăn: cỡ 120%');
  await t.photo('editing');
  await app.mouse(60, 1200, 'move');
  await press('alt+f3');
  await says('nav_hud', 'Đã lưu vị trí Mini-HUD');
  // The message adds a line for 2 s; the size counts once it is gone.
  await waitUntil(async () => { const h = await hud(); return h && Math.abs(h.h / HINT_H - 1.2) < 0.05; }, 6000, 80);
  const placed = await hud();
  t.check('it stays there after saving', near(placed, old, 800, 400), { old, placed });
  t.check('and is 20 % larger', Math.abs(placed.h / HINT_H - 1.2) < 0.05, placed);
  t.check('saved in the settings', app.config().nav_hud_position === 'custom' && app.config().nav_hud_scale === 1.2, app.config().nav_hud_custom_pos);

  // Out of edit mode the mouse belongs to the game again.
  await altDrag(app, { x: placed.x + 200, y: placed.y + 30 }, { x: 300, y: 1000 });
  await app.mouse(placed.x + 200, placed.y + 30, 'wheel', 240);
  await app.mouse(60, 1200, 'move');
  await walk(app, 97, 110);
  t.check('dragging and scrolling over it do nothing outside edit mode', await untilSame(placed), { placed, now: await hud() });

  // Esc leaves edit mode, and only then is a key the app takes from the game.
  await press('alt+f3');
  await says('nav_hud', 'Alt + F3: xong');
  await press('esc');
  await says('nav_hud', 'Đã lưu vị trí Mini-HUD');
  const esc = await app.press('esc');
  t.check('the next Esc goes to the game', !esc.swallowed && !esc.up_swallowed, esc);

  // A new start of the app.
  await restartApp(w);
  app = w.app;
  let leads = false;
  for (let i = 0; i < 8 && !leads; i++) {
    await walk(app, 97, 110);
    leads = await untilLeadsTo(app, '', 3000).then(() => true, () => false);
  }
  t.check('after a restart the HUD leads to the chest again, with the web map left open', leads);
  await untilRead(app, 'nav_hud', /batch of ship/i, 8000, 'the chest hint');
  t.check('at the place and size the player chose', await untilSame(placed), { placed, now: await hud() });
  await t.photo('restarted');

  /** Alt+X twice: away at once with a message and a beep, back at once with the same. */
  async function toggle(when, whileOff) {
    let since = app.mark();
    await press('alt+x');
    t.check(`Alt+X hides the HUD ${when}`, await waitUntil(async () => !await hud(), 500, 30));
    await says('toast', 'Đã tắt Mini-HUD');
    t.check('with a beep', app.events.slice(since).some((e) => e.ev === 'sound'));
    if (whileOff) await whileOff();
    t.check('it stays hidden', !await hud(), await hud());
    since = app.mark();
    await press('alt+x');
    t.check(`Alt+X brings the HUD back ${when}`, await waitUntil(hud, 1500, 30));
    await says('nav_hud', 'Đã bật Mini-HUD');
    t.check('with a beep', app.events.slice(since).some((e) => e.ev === 'sound'));
    // The message goes away after 1.8 s; the HUD must not go with it.
    await waitUntil(async () => !/bat mini/i.test(await app.read('nav_hud').catch(() => '')), 4000, 100);
    t.check(`the HUD is there to stay ${when}`, await hud());
  }
}

/** Height of the HUD with the hint of the near chest, at 100 % on a 1440p game. */
const HINT_H = 166;
const near = (now, old, dx, dy) => now && Math.abs(now.x - old.x - dx) <= 60 && Math.abs(now.y - old.y - dy) <= 3;
const same = (a, b) => a && b && Math.abs(a.x - b.x) <= 3 && Math.abs(a.y - b.y) <= 3 && Math.abs(a.h - b.h) <= 3 && Math.abs(a.w - b.w) <= 12;
