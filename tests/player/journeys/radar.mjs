import { altDragSurface, altGrowSurface, crop, difference, likeness, overlay, picture, restartApp, startAtChests, untilReads, walkIntoView } from '../lib/pins.mjs';
import { waitUntil } from '../lib/cdp.mjs';
import { walk } from '../lib/routes.mjs';
import { closePopup, openConnected } from './popup_opens.mjs';

export const id = 'radar';
export const title = 'Alt+` bật/tắt Radar đúng chỗ 1440p, hiện nhân vật và ghim, di chuyển theo bước đi; Alt+F3 kéo và đổi cỡ nhớ sau khi mở lại';
export const covers = ['hotkey:radar_toggle', 'overlay:GenshinHelperRadarMap', 'event:RADAR_UPDATED'];
export const world = { session: 'sess_20261127_011306' };

const DEFAULT_1440P = { x: 1933, y: 1010, w: 614, h: 425 };

export async function run(w, t) {
  let { app } = w;
  const radar = () => overlay(app, 'radar');
  const press = async (keys) => {
    const key = await app.press(keys);
    t.check(`the game never sees ${keys}`, key.swallowed && key.up_swallowed, key);
  };

  await walkIntoView(w, 97, 110);
  t.check('the Radar is off by default', !await radar(), await radar());

  // Alt+` turns Radar on at its 1440p default corner.
  let since = app.mark();
  await press('alt+`');
  const beep = await app.waitEvent((e) => e.ev === 'sound', 2000, 'the radar-on beep', since);
  t.check('turning Radar on beeps', beep.kind === 'info', beep);
  await app.waitEvent((e) => e.ev === 'shown' && e.surface === 'toast', 2000, 'the radar-on toast', since);
  const toastText = await app.read('toast').catch((e) => e.message);
  t.check('the toast says Radar is on', await untilReads(app, 'toast', 'Đã bật Bản đồ nổi Live'), toastText);
  // Reported product fault: handle_radar_toggle_hotkey checks radar_waiting_for_position() before
  // tracking_loop pushes the first RadarScene, so the subtitle says it is waiting for a position.
  t.known('the radar-on toast does not claim it waits for a position when the position is already known',
    likeness(toastText, 'Vẫn kéo và đổi cỡ') < 0.6, toastText);

  const initial = await waitUntil(radar, 4000, 40);
  t.check('the Radar appears at the 1440p default rect (1933, 1010, 614x425)',
    initial && sameRect(initial, DEFAULT_1440P, 2), initial);

  // Wait for map tiles to finish loading (two consecutive frames match) so the diff below proves pins.
  const settledPic = async () => {
    let prev = null;
    return waitUntil(async () => {
      const p = await picture(w, t.dir, 'radar');
      const rich = countDistinctShades(crop(p, 40, 40, p.width - 80, p.height - 80)) > 80;
      const same = Boolean(rich && prev && difference(prev, p) < 0.002);
      prev = rich ? p : null;
      return same && p;
    }, 8000, 180);
  };
  const withoutPins = await settledPic();
  t.check('the Radar draws map tiles', Boolean(withoutPins));
  t.check('the player arrow is drawn at the centre of the Radar',
    withoutPins && hasPlayerArrow(withoutPins), withoutPins && centerStats(withoutPins));
  await t.photo('radar_no_pins');

  await startAtChests(w);
  const withPins = await waitUntil(async () => {
    const p = await picture(w, t.dir, 'radar');
    return withoutPins && difference(withoutPins, p) > 0.008 && p;
  }, 8000, 100);
  t.check('switching on chests draws pins on the Radar', Boolean(withPins));
  await t.photo('radar_with_pins');

  // Walk from frame 111 to 171: the map underneath the player must scroll (catches radar-frozen).
  const beforeWalk = withPins || withoutPins;
  await walk(app, 111, 171);
  const afterWalk = await waitUntil(async () => {
    const p = await picture(w, t.dir, 'radar');
    return mapScrollDiff(beforeWalk, p) > 0.08 && p;
  }, 5000, 100);
  const lastPic = afterWalk || (await radar() ? await picture(w, t.dir, 'radar') : null);
  const scrollDiff = lastPic ? mapScrollDiff(beforeWalk, lastPic) : null;
  t.check('the Radar map moves as the player walks', Boolean(afterWalk), { scrollDiff });
  await t.photo('radar_walked');

  // Verify RADAR_UPDATED reached the extension popup live.
  const popup = await openConnected(w);
  const popupOn = await popup.eval(`document.querySelector('#toggle-radar-enabled').checked`);
  t.check('the extension reflects Radar enabled via RADAR_UPDATED', popupOn);
  await closePopup(w);
  await waitUntil(radar, 3000, 40);

  // Alt+F3 edit mode: move Radar up-left away from the screen edge, then drag bottom-right edge to resize.
  const beforeEdit = await radar();
  await press('alt+f3');
  await waitUntil(async () => /Alt/i.test(await app.read('radar').catch(() => '')), 3000, 80);

  // Move up-left so growing the bottom-right corner does not hit the 2560x1440 screen edge.
  const dragFrom = { x: beforeEdit.x + Math.round(beforeEdit.w / 2), y: beforeEdit.y + Math.round(beforeEdit.h / 2) };
  const dragTo = { x: dragFrom.x - 360, y: dragFrom.y - 300 };
  await altDragSurface(app, 'radar', dragFrom, dragTo, 45);
  const moved = await waitUntil(async () => {
    const r = await radar();
    return r && Math.abs(r.x - (beforeEdit.x - 360)) <= 40 && Math.abs(r.y - (beforeEdit.y - 300)) <= 40 && r;
  }, 2000, 40);
  t.check('Alt-drag moves the Radar in edit mode', Boolean(moved), { beforeEdit, moved: await radar() });

  // Grab inside the bottom-right 10 px resize border and drag outward +96x+84.
  const cur = moved || await radar();
  await altGrowSurface(app, 'radar', 96, 84);
  const resized = await waitUntil(async () => {
    const r = await radar();
    return r && r.w >= cur.w + 60 && r.h >= cur.h + 50 && r;
  }, 2000, 40);
  t.check('dragging the Radar edge in edit mode resizes it', Boolean(resized), { cur, resized: await radar() });
  await t.photo('radar_edited');

  // Move cursor away from overlays and save edit mode.
  await app.mouse(60, 1200, 'move');
  await press('alt+f3');
  const saved = await waitUntil(() => {
    const rr = app.config().radar_rect;
    return Array.isArray(rr) && rr.length === 4 && rr;
  }, 4000, 60);
  const placed = await radar();
  t.check('the moved and resized rect is saved as radar_rect in config', Boolean(saved), saved);
  t.check('saved radar_rect matches the placed Radar geometry',
    Boolean(saved && placed)
    && Math.abs(saved[0] * 2560 - placed.x) <= 8
    && Math.abs(saved[1] * 1440 - placed.y) <= 8
    && Math.abs(saved[2] * 2560 - placed.w) <= 8
    && Math.abs(saved[3] * 1440 - placed.h) <= 8, { saved, placed });

  // Restart the app and confirm the Radar comes back at the saved place and size.
  await restartApp(w);
  app = w.app;
  await walk(app, 97, 110);
  const afterRestart = await waitUntil(radar, 8000, 60);
  t.check('after restarting the app, the Radar keeps its saved place and size',
    afterRestart && placed && sameRect(afterRestart, placed, 6), { placed, afterRestart });
  await t.photo('radar_restarted');

  // Alt+` hides Radar and keeps it off while walking.
  since = app.mark();
  await press('alt+`');
  t.check('Alt+` hides the Radar', await waitUntil(async () => !await radar(), 2000, 40));
  t.check('hiding Radar shows a toast', await untilReads(app, 'toast', 'Đã tắt Bản đồ nổi Live'), await app.read('toast').catch((e) => e.message));
  t.check('hiding Radar saves radar_enabled = false', app.config().radar_enabled === false, app.config().radar_enabled);
  const markWalk = app.mark();
  await walk(app, 111, 130);
  t.check('the Radar stays off while walking', !app.events.slice(markWalk).some((e) => e.ev === 'shown' && e.surface === 'radar'));
}

const sameRect = (a, b, tol = 2) =>
  Math.abs(a.x - b.x) <= tol && Math.abs(a.y - b.y) <= tol && Math.abs(a.w - b.w) <= tol && Math.abs(a.h - b.h) <= tol;

function countDistinctShades(pic) {
  const shades = new Set();
  for (let i = 0; i < pic.data.length; i += 3) {
    shades.add((pic.data[i] >> 4) << 8 | (pic.data[i + 1] >> 4) << 4 | (pic.data[i + 2] >> 4));
  }
  return shades.size;
}

/** Checks for the bright cyan/white star-dart player arrow drawn at the exact centre of the Radar. */
function centerStats(pic) {
  const cx = Math.floor(pic.width / 2), cy = Math.floor(pic.height / 2);
  const box = crop(pic, cx - 16, cy - 16, 32, 32);
  let brightCyan = 0, darkCasing = 0;
  for (let i = 0; i < box.data.length; i += 3) {
    const [r, g, b] = [box.data[i], box.data[i + 1], box.data[i + 2]];
    if (b >= 190 && g >= 170 && r >= 90) brightCyan++;
    if (r < 45 && g < 55 && b < 70) darkCasing++;
  }
  return { brightCyan, darkCasing };
}

const hasPlayerArrow = (pic) => {
  const { brightCyan, darkCasing } = centerStats(pic);
  return brightCyan >= 25 && darkCasing >= 15;
};

/** Pixel difference across the outer ring of the map, excluding borders and the fixed centre arrow. */
function mapScrollDiff(a, b) {
  if (a.width !== b.width || a.height !== b.height) return 1;
  const cx = a.width / 2, cy = a.height / 2;
  let diff = 0, total = 0;
  for (let y = 32; y < a.height - 32; y++) {
    for (let x = 32; x < a.width - 32; x++) {
      if (Math.hypot(x - cx, y - cy) < 58) continue;
      total++;
      const i = (y * a.width + x) * 3;
      if (Math.abs(a.data[i] - b.data[i]) + Math.abs(a.data[i + 1] - b.data[i + 1]) + Math.abs(a.data[i + 2] - b.data[i + 2]) > 55) diff++;
    }
  }
  return total ? diff / total : 0;
}
