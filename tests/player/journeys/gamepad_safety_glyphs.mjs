import { waitUntil } from '../lib/cdp.mjs';
import { CHESTS, difference, overlay, picture, showPins, untilReads, walkIntoView } from '../lib/pins.mjs';
import { untilLeadsTo, walk } from '../lib/routes.mjs';

export const id = 'gamepad-safety-glyphs';
export const title = 'Tay cầm an toàn: nút đơn và cần không kích hoạt, bản đồ web vẫn dùng được, cửa sổ khác không kích hoạt, giữ nút và rút cắm lại vẫn chạy, và biểu tượng HUD theo Xbox/PlayStation';
export const covers = ['overlay:GenshinHelperNavMiniHud', 'overlay:GenshinHelperRadarMap'];
export const world = {
  session: 'sess_20261127_011306',
  account: {},
  frames: 'full',
  config: {
    gamepad: {
      enabled: true,
      user_configured: true,
      glyph_style: 'auto',
      bindings: {
        nav_mark: 'r3+lb',
        nav_undo: 'r3+b',
        nav_next: 'r3+rb',
        nav_unlock: 'r3+l3',
        nav_guide: 'r3+y',
        nav_toggle: 'l3+lb',
        radar_toggle: 'lt+dpad_up',
        switch: 'r3+view',
      },
    },
  },
};

const noSoundWithin = (app, since, ms, what) =>
  app.waitEvent((e) => e.ev === 'sound', ms, what, since).then((ev) => ev, () => null);

export async function run(w, t) {
  const { app } = w;
  // Walk to frame 171 (13.8 m from the containers chest, <= 14 m compact threshold) before enabling
  // chests so the Mini-HUD picks it immediately and displays the controller button hint line.
  await walkIntoView(w, 97, 110);
  await app.desktop({ gamepad_hud: true });
  await walk(app, 111, 171, 3);
  await showPins(w, 'Rương Thường');
  if (!await untilLeadsTo(app, '', 3000).then(() => true, () => false)) {
    await walk(app, 168, 171, 2);
    await untilLeadsTo(app, '', 6000);
  }
  await app.until(
    (s) => s.nav && s.nav.target_id === CHESTS.containers.id,
    4000,
    'containers chest targeted within 14 m',
  );

  // 1. Plug Xbox controller -> Mini-HUD shows Xbox symbols.
  await app.plugGamepad('xbox', 0);
  await app.until(
    (s) => s.gamepad && s.gamepad.detected_glyph_style === 'xbox'
      && s.gamepad.connected_controllers.length === 1
      && s.gamepad.foreground_active === true,
    3000,
    'Xbox controller active',
  );
  const xboxMark = await untilReads(app, 'nav_hud', 'R3 + LB', 4000);
  const xboxGuide = await untilReads(app, 'nav_hud', 'R3 + Y', 4000);
  const xboxText = await app.read('nav_hud');
  t.check('Mini-HUD shows Xbox button symbols while game shows controller HUD',
    xboxMark && xboxGuide, xboxText);
  const xboxHud = await picture(w, t.dir, 'nav_hud');
  await t.photo('hud_xbox');

  // 2. Single game buttons, analog sticks, and below-threshold LT must not trigger anything.
  let since = app.mark();
  for (const btn of ['a', 'b', 'x', 'y', 'lb', 'rb', 'l3', 'r3', 'dpad_up', 'dpad_down', 'dpad_left', 'dpad_right']) {
    await app.pressGamepad(btn, { holdMs: 30 });
  }
  await app.gamepad('set', { lx: 1.0, ly: -1.0, rx: -0.8, ry: 0.9 });
  await app.gamepad('set', { reset: true });
  await app.gamepad('set', { buttons: ['dpad_up'], lt: 0.30 });
  await noSoundWithin(app, since, 120, 'unexpected sound on below-threshold LT');
  await app.gamepad('release');
  const straySound = await noSoundWithin(app, since, 180, 'unexpected sound from single buttons/sticks');
  const stAfterSingle = await app.state();
  t.check('single buttons, sticks, and below-threshold LT trigger nothing',
    !straySound
      && w.account.markedIds(2).length === 0
      && !await overlay(app, 'radar')
      && Boolean(await overlay(app, 'nav_hud'))
      && !stAfterSingle.nav.locked_target_id
      && !stAfterSingle.nav.user_locked_id,
    { straySound, marked: w.account.markedIds(2), radar: await overlay(app, 'radar'), nav: stAfterSingle.nav });

  // 3. Hold latch & analog trigger hysteresis: holding LT+D-Up toggles Radar once, not repeatedly.
  await app.gamepad('hold', { lt: 0.85 });
  await app.gamepad('hold', { buttons: ['dpad_up'] });
  const radarOn = await app.until(
    (s) => s.surfaces.find((x) => x.name === 'radar' && x.visible),
    3000,
    'radar opened by LT+D-Up',
  );
  // Wait past the 120 ms retrigger guard while still holding LT+D-Up; Radar must stay ON.
  const stayedOn = !(await app.until(
    (s) => !s.surfaces.find((x) => x.name === 'radar' && x.visible),
    260,
    'radar double-toggled while held',
  ).catch(() => null));
  // Dip LT into the hysteresis band (0.38..0.50) and pull back to 0.85 -> must stay ON without double-fire.
  await app.gamepad('hold', { lt: 0.42 });
  const dippedOff = await app.until(
    (s) => !s.surfaces.find((x) => x.name === 'radar' && x.visible),
    80,
    'radar dipped off',
  ).catch(() => null);
  await app.gamepad('hold', { lt: 0.85 });
  const bounceOff = await app.until(
    (s) => !s.surfaces.find((x) => x.name === 'radar' && x.visible),
    180,
    'radar re-triggered from hysteresis bounce',
  ).catch(() => null);
  t.check('holding LT+D-Up latches once and ignores analog trigger jitter in hysteresis band',
    Boolean(radarOn) && stayedOn && !dippedOff && !bounceOff,
    { radarOn: Boolean(radarOn), stayedOn, dippedOff: Boolean(dippedOff), bounceOff: Boolean(bounceOff) });
  await app.gamepad('release');
  // Wait for unlatch/retrigger guard (120 ms) before second press closes Radar.
  await noSoundWithin(app, app.mark(), 160, 'unexpected sound on release');
  await app.pressGamepad('lt+dpad_up');
  const radarOff = await app.until(
    (s) => !s.surfaces.find((x) => x.name === 'radar' && x.visible),
    3000,
    'radar closed by second LT+D-Up',
  );
  t.check('second LT+D-Up after release closes Radar', Boolean(radarOff));

  // 4a. With the map browser in front, controller actions still work and `switch` returns to the game.
  await app.desktop({ focus: 'browser', browser_open: true, game_covered: false });
  await app.until((s) => s.gamepad && s.gamepad.foreground_active === true, 2000, 'gamepad active while map browser focused');
  await app.pressGamepad('r3+rb');
  const lockedInBrowser = await app.until(
    (s) => s.nav && (s.nav.locked_target_id || s.nav.user_locked_id),
    4000,
    'nav_next locks chest while map browser is focused',
  );
  await app.pressGamepad('r3+l3');
  const unlockedInBrowser = await app.until(
    (s) => s.nav && !s.nav.locked_target_id && !s.nav.user_locked_id,
    4000,
    'nav_unlock unlocks chest while map browser is focused',
  );
  const swBackMark = app.mark();
  await app.pressGamepad('r3+view');
  const swBackEv = await app.waitEvent(
    (e) => e.ev === 'focus' && e.window === 'game',
    2500,
    'switch returns focus to game from map browser',
    swBackMark,
  );
  t.check('map browser in front keeps controller active (nav_next, nav_unlock, switch back to game)',
    Boolean(lockedInBrowser && unlockedInBrowser && swBackEv.window === 'game'),
    { lockedInBrowser, unlockedInBrowser, swBackEv });

  // 4b. Any other window in front (desktop, chat, non-map browser) triggers nothing.
  await app.desktop({ focus: 'other', game_covered: false });
  await app.until((s) => s.gamepad && s.gamepad.foreground_active === false, 2000, 'gamepad inactive while other window focused');
  since = app.mark();
  for (const combo of ['r3+lb', 'l3+lb', 'lt+dpad_up', 'r3+rb', 'r3+view']) {
    await app.pressGamepad(combo);
  }
  const otherSound = await noSoundWithin(app, since, 220, 'unexpected sound while other window focused');
  const otherFocus = app.events.slice(since).find((e) => e.ev === 'focus' && e.window !== 'other');
  const stAfterOther = await app.state();
  t.check('controller combos do nothing while another window is in front',
    !otherSound
      && !otherFocus
      && w.account.markedIds(2).length === 0
      && !await overlay(app, 'radar')
      && stAfterOther.ui.nav_hud_enabled === true
      && !stAfterOther.nav.locked_target_id
      && !stAfterOther.nav.user_locked_id,
    {
      otherSound,
      otherFocus,
      marked: w.account.markedIds(2),
      radar: await overlay(app, 'radar'),
      hudEnabled: stAfterOther.ui.nav_hud_enabled,
      nav: stAfterOther.nav,
    });
  await app.desktop({ focus: 'game' });
  await app.until((s) => s.gamepad && s.gamepad.foreground_active === true, 2000, 'gamepad active after returning to game');

  // 5. Unplugging mid-hold triggers nothing; re-plugging clears held modifiers and works without restart.
  await app.gamepad('hold', { buttons: ['r3'], lt: 0.85 });
  await noSoundWithin(app, app.mark(), 80, 'unexpected sound holding r3+lt');
  since = app.mark();
  await app.unplugGamepad(0);
  await app.until((s) => s.gamepad && s.gamepad.connected_controllers.length === 0, 3000, 'controller unplugged');
  const unplugSound = await noSoundWithin(app, since, 180, 'unexpected sound on mid-hold unplug');
  t.check('unplugging mid-hold triggers nothing and keeps the app running',
    !unplugSound && w.account.markedIds(2).length === 0 && !await overlay(app, 'radar'),
    { unplugSound, marked: w.account.markedIds(2) });

  await app.plugGamepad('xbox', 0);
  await app.until((s) => s.gamepad && s.gamepad.connected_controllers.length === 1, 3000, 'controller re-plugged');
  since = app.mark();
  await app.pressGamepad('lb');
  await app.pressGamepad('dpad_up');
  const stuckSound = await noSoundWithin(app, since, 180, 'unexpected sound from stale held modifier');
  t.check('re-plugging clears held modifiers so single LB / D-Up do not fire',
    !stuckSound && w.account.markedIds(2).length === 0 && !await overlay(app, 'radar'),
    { stuckSound, marked: w.account.markedIds(2) });

  await app.pressGamepad('r3+lb');
  const markedAfterReplug = await waitUntil(() => w.account.markedIds(2).includes(Number(CHESTS.containers.id)), 8000, 60);
  await app.pressGamepad('r3+b');
  const unmarkedAfterReplug = await waitUntil(() => !w.account.markedIds(2).includes(Number(CHESTS.containers.id)), 8000, 60);
  t.check('re-plugged Xbox controller works without restart',
    Boolean(markedAfterReplug && unmarkedAfterReplug));

  // 6. Switching to PlayStation DualSense updates HUD symbols via RawInput HID detection and still dispatches.
  await app.unplugGamepad(0);
  await app.until((s) => s.gamepad && s.gamepad.connected_controllers.length === 0, 3000, 'Xbox unplugged before PlayStation');
  await app.plugGamepad('playstation', 0);
  const psState = await app.until(
    (s) => s.gamepad && s.gamepad.detected_glyph_style === 'playstation'
      && s.gamepad.connected_controllers.some((c) => c.backend === 'rawinput_hid' && c.vid_pid === '054C:0CE6')
      && s.gamepad,
    3000,
    'DualSense RawInput HID detected',
  );
  const psL1 = await untilReads(app, 'nav_hud', 'R3 + L1', 4000);
  const psText = await app.read('nav_hud');
  const psHud = await picture(w, t.dir, 'nav_hud');
  await t.photo('hud_playstation');
  const hudDiff = difference(xboxHud, psHud);
  t.check('Mini-HUD switches to PlayStation symbols (R3 + L1) when DualSense plugs in',
    psL1 && !/R3\s*\+\s*LB/i.test(psText) && !/R3\s*\+\s*Y/i.test(psText) && hudDiff > 0.002,
    { psText, hudDiff, psState });

  await app.pressGamepad('r3+lb');
  const psMarked = await waitUntil(() => w.account.markedIds(2).includes(Number(CHESTS.containers.id)), 8000, 60);
  await app.pressGamepad('r3+b');
  const psUnmarked = await waitUntil(() => !w.account.markedIds(2).includes(Number(CHESTS.containers.id)), 8000, 60);
  t.check('PlayStation DualSense drives real mark and undo actions', Boolean(psMarked && psUnmarked));

  // 7. Switching the game back to Desktop HUD restores keyboard hints even with DualSense still plugged in.
  await app.desktop({ gamepad_hud: false });
  await walk(app, 168, 171, 2);
  const kbBack = await untilReads(app, 'nav_hud', 'Alt + F', 4000);
  t.check('Mini-HUD reverts to keyboard hints when game switches back to desktop HUD',
    kbBack, await app.read('nav_hud'));
}
