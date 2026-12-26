import { waitUntil } from '../lib/cdp.mjs';
import { picture } from '../lib/pins.mjs';
import { backToGame, fixture, importRoute, openRoutePage, openTools, untilLeadsTo, untilRead, walk } from '../lib/routes.mjs';
import { closePopup, pick } from './popup_opens.mjs';

export const id = 'route-m-map';
export const title = 'Đang chạy tuyến, bấm M: bản đồ trong game khoanh đúng chỗ của tuyến, kéo đi xa thì có mũi tên chỉ về, đóng M thì hết';
export const covers = ['popup:select-mmap-overlay-mode', 'overlay:GHMMapGuide'];
// Natlan: M opens at frame 417 on the route, the map is dragged north until 444, then closed at 455.
export const world = { session: 'sess_20261127_012040' };

/** Middle and size, on the game screen, of what the M-map overlay draws in one colour below its label. */
async function drawn(w, dir, isInk) {
  const { surfaces } = await w.app.state();
  const s = surfaces.find((x) => x.name === 'mmap_guide');
  const { width, height, data } = await picture(w, dir, 'mmap_guide');
  const box = [Infinity, Infinity, -Infinity, -Infinity];
  for (let y = 45; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const i = (y * width + x) * 3;
      if (!isInk(data[i], data[i + 1], data[i + 2])) continue;
      box[0] = Math.min(box[0], x); box[1] = Math.min(box[1], y); box[2] = Math.max(box[2], x); box[3] = Math.max(box[3], y);
    }
  }
  return { x: s.x + (box[0] + box[2]) / 2, y: s.y + (box[1] + box[3]) / 2, w: box[2] - box[0], h: box[3] - box[1] };
}
const outline = (r, g, b) => r > 200 && g > 130 && b < 120; // the yellow the app gives the first section
const cream = (r, g, b) => r > 230 && g > 210 && b > 150;
const near = (a, x, y, px) => Math.hypot(a.x - x, a.y - y) <= px;

export async function run(w, t) {
  const { app } = w;
  await walk(app, 380, 402);
  await w.untilWeb((s) => s.player && s, 15000, 'the player arrow');
  const page = await openRoutePage(w, 'import');
  await importRoute(page, [fixture('lakeside.ghroute.json')], 'Lake Loop');
  await backToGame(w, page);
  await untilLeadsTo(app, 'Old Stone');

  // The map opens where the route is: its section is outlined there.
  let since = app.mark();
  await walk(app, 403, 424);
  await app.waitEvent((e) => e.ev === 'shown' && e.surface === 'mmap_guide', 4000, 'the guide on the map', since);
  await untilRead(app, 'mmap_guide', /S[1l]\/2\W+Lake Shore/, 4000, 'the section of the route');
  const ring = await drawn(w, t.dir, outline);
  await t.photo('map_opened');
  // Screen position of the lake shore on this frame of the recording, read off the picture by eye.
  t.check('the section is outlined where it lies on the game map', near(ring, 1265, 661, 25) && ring.w > 60 && ring.w < 140, ring);
  t.check('the Mini-HUD leaves the big map alone', !(await app.state()).surfaces.find((s) => s.name === 'nav_hud').visible);

  // Dragged away to Nod-Krai: an arrow at the edge shows the way back, almost straight down.
  await walk(app, 425, 444);
  await untilRead(app, 'mmap_guide', /Lake Loop/, 4000, 'the name of the route');
  const arrow = await drawn(w, t.dir, cream);
  await t.photo('map_dragged');
  t.check('an arrow at the lower edge points back to the route', near(arrow, 1360, 1238, 60), arrow);

  // Closing the map takes the guide away and brings the Mini-HUD back.
  since = app.mark();
  await walk(app, 445, 480);
  await app.waitEvent((e) => e.ev === 'hidden' && e.surface === 'mmap_guide', 3000, 'the guide going away', since);
  t.check('nothing is left of the guide in the world', !(await app.state()).surfaces.find((s) => s.name === 'mmap_guide').visible);
  await untilRead(app, 'nav_hud', /\w/, 6000, 'the Mini-HUD again');

  // Switched off in the popup, the map stays clean.
  const popup = await openTools(w);
  await pick(popup, '#select-mmap-overlay-mode', 'off');
  t.check('the off setting is saved', await waitUntil(() => app.config().mmap_overlay_mode === 'off', 3000, 40));
  await closePopup(w);
  since = app.mark();
  await walk(app, 403, 424);
  await app.waitEvent((e) => e.ev === 'sound', 4000, 'the beep of the opened map', since);
  t.check('with the guide switched off the map stays clean', !app.events.slice(since).some((e) => e.ev === 'shown' && e.surface === 'mmap_guide'));
}
