import { overlay } from '../lib/pins.mjs';
import { waitUntil } from '../lib/cdp.mjs';
import { installFakeAccount } from '../lib/fake_hoyolab.mjs';
import { walk } from '../lib/routes.mjs';
import { MAP_URL } from '../lib/world.mjs';

export const id = 'focus-window';
export const title = 'Alt+Q chuyển qua lại game và trình duyệt, lớp phủ hiện lại nhanh; che/thu nhỏ/tắt game thì ẩn, màn hình phụ vẫn hiện HUD; chỉ nuốt phím khi game đang chọn';
export const covers = ['hotkey:switch', 'event:FOCUS_MAP_TAB', 'overlay:GenshinHelperNavMiniHud'];
// Start with no page loaded yet so we can also verify opening the web map while standing still.
export const world = { session: 'sess_20261127_011306', url: null };

export async function run(w, t) {
  const { app } = w;
  const hud = () => overlay(app, 'nav_hud');
  const radar = () => overlay(app, 'radar');
  const bothOn = async () => Boolean(await hud() && await radar());
  const bothOff = async () => !await hud() && !await radar();

  // Walk first so the app knows our position while the character stands still, then open HoYoLAB.
  await walk(app, 97, 110);
  await waitUntil(hud, 5000, 40);
  w.account = await installFakeAccount(w.page);
  await w.page.send('Page.navigate', { url: MAP_URL(2, 'vi-vn') });
  await w.mapReady();
  // Reported product fault: opening the web map while the character stands still shows no player arrow.
  t.known('opening the web map while the character stands still shows the player arrow',
    Boolean(await waitUntil(async () => (await w.web()).player, 3500, 80)), await w.web());

  // Switch Radar on too so we track both Mini-HUD and Radar across every focus/window state.
  await app.press('alt+`');
  t.check('both Mini-HUD and Radar are visible while the game has focus', await waitUntil(bothOn, 4000, 40));

  // Keys are swallowed while the game has focus.
  const inGameKey = await app.press('alt+e');
  t.check('hotkeys are swallowed while the game has focus', inGameKey.swallowed && inGameKey.up_swallowed, inGameKey);

  // Open a second browser tab so FOCUS_MAP_TAB must actually switch back to the HoYoLAB tab.
  await waitUntil(() => w.link.requests('/poll').some((e) => e.status === 200), 10000, 50);
  const otherTab = await w.chrome.newPage();
  await otherTab.send('Page.bringToFront');
  await waitUntil(() => w.page.eval(`document.visibilityState === 'hidden'`), 3000, 40);

  // Single monitor: Alt+Q switches focus to the browser (covering the game) and focuses the map tab.
  await app.desktop({ monitors: 1, game_covered: true, focus: 'game' });
  let since = app.mark();
  const toBrowser = await app.press('alt+q');
  t.check('Alt+Q from the game is swallowed', toBrowser.swallowed && toBrowser.up_swallowed, toBrowser);
  await app.waitEvent((e) => e.ev === 'focus' && e.window === 'browser', 2000, 'focus moving to the browser', since);
  t.check('Alt+Q activates the HoYoLAB map tab via FOCUS_MAP_TAB',
    await waitUntil(() => w.page.eval(`document.visibilityState === 'visible'`), 5000, 50));
  t.check('overlays hide when the browser covers the game on a single monitor',
    await waitUntil(bothOff, 2000, 40), { hud: await hud(), radar: await radar() });
  const browserKey = await app.press('alt+e');
  t.check('hotkeys are not swallowed while the browser has focus', !browserKey.swallowed && !browserKey.up_swallowed, browserKey);
  await otherTab.send('Page.close');

  // Alt+Q from the browser switches back to the game; overlays return in ~0.3 s.
  since = app.mark();
  const backAt = Date.now();
  const toGame = await app.press('alt+q');
  t.check('Alt+Q from the browser is not swallowed', !toGame.swallowed && !toGame.up_swallowed, toGame);
  await app.waitEvent((e) => e.ev === 'focus' && e.window === 'game', 2000, 'focus returning to the game', since);
  const cameBack = await waitUntil(bothOn, 2000, 20);
  const returnMs = Date.now() - backAt;
  t.note('overlays return after Alt+Q', `${returnMs} ms`);
  t.check('overlays come back quickly (~0.3 s) after Alt+Q returns to the game',
    cameBack && returnMs < 1200, { cameBack, returnMs });

  // Another window covering the game hides both overlays (catches hud-over-other-windows).
  await app.desktop({ game_covered: true, focus: 'other' });
  t.check('another window covering the game hides both overlays',
    await waitUntil(bothOff, 2000, 40), { hud: await hud(), radar: await radar() });
  const otherKey = await app.press('alt+e');
  t.check('hotkeys are not swallowed while another window has focus', !otherKey.swallowed && !otherKey.up_swallowed, otherKey);
  await t.photo('covered');

  // Return to the game.
  await app.desktop({ focus: 'game' });
  t.check('overlays come back when the game regains focus', await waitUntil(bothOn, 2000, 30));

  // Second monitor: game is still visible (uncovered) while another app has focus.
  await app.desktop({ monitors: 2, game_covered: false, focus: 'other' });
  // Wait long enough for the 400 ms radar lease and at least two 250 ms unfocused tracking ticks.
  const radarDropped = await waitUntil(async () => !await radar(), 900, 40);
  t.check('on a second monitor the Mini-HUD stays visible when another app has focus',
    Boolean(await hud()), await hud());
  // Reported product fault: tracking_loop stops pushing RadarScene while unfocused, so the Radar's
  // 400 ms lease timer hides it even though the game window is still uncovered on monitor 1.
  t.known('on a second monitor the Radar stays visible too instead of disappearing after 0.4 s',
    !radarDropped && Boolean(await radar()), { radarDropped, radar: await radar() });
  const secondMonKey = await app.press('alt+e');
  t.check('hotkeys are not swallowed when another app on a second monitor has focus',
    !secondMonKey.swallowed && !secondMonKey.up_swallowed, secondMonKey);

  // Back to game: both overlays visible again.
  await app.desktop({ focus: 'game' });
  t.check('both overlays are back after focusing the game from a second monitor', await waitUntil(bothOn, 2000, 30));

  // Minimise the game (game_minimized only takes effect when sent together with game_open).
  await app.desktop({ game_open: true, game_minimized: true, focus: 'other' });
  t.check('minimising the game hides both overlays',
    await waitUntil(bothOff, 2000, 40), { hud: await hud(), radar: await radar() });
  await app.desktop({ game_open: true, game_minimized: false, focus: 'game' });
  t.check('restoring the minimised game brings both overlays back',
    await waitUntil(bothOn, 3000, 40), { hud: await hud(), radar: await radar() });

  // Close the game and reopen it.
  await app.desktop({ game_open: false, game_minimized: false, focus: 'other' });
  t.check('closing the game hides both overlays',
    await waitUntil(bothOff, 2500, 40), { hud: await hud(), radar: await radar() });
  await app.desktop({ game_open: true, game_minimized: false, focus: 'game' });
  t.check('reopening the game brings both overlays back',
    await waitUntil(bothOn, 4000, 50), { hud: await hud(), radar: await radar() });
  const finalKey = await app.press('alt+e');
  t.check('hotkeys are swallowed again after the game reopens', finalKey.swallowed && finalKey.up_swallowed, finalKey);
}
