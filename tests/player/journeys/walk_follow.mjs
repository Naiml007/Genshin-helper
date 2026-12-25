export const id = 'walk-follow';
export const title = 'Đi bộ trong game: mũi tên trên web map đi theo mượt, đúng chỗ, đúng hướng';
export const covers = ['play:walk'];
export const world = { session: 'sess_20261127_011306', reducedMotion: false };

// World positions of the blessed replay of this recording (tests/qa_baseline.json guards those).
const PATH = [[301, -7185, -5075], [338, -7168, -5067], [410, -7161, -5065], [440, -7146, -5063]];

export async function run(w, t) {
  await w.app.play(200, 444);
  await w.untilWeb((s) => s.player && s, 15000, 'the player arrow');
  for (const [frame, lat, lng] of PATH) {
    await w.app.until((s) => s.frame >= frame, 20000, `frame ${frame}`);
    // The arrow may trail the game by a moment, but it must get there.
    const web = await w.untilWeb((s) => s.player && Math.hypot(s.player.lat - lat, s.player.lng - lng) < 6 && s, 1500, `the arrow at frame ${frame}`);
    t.check(`the arrow stays in view at frame ${frame}`, web.marker && web.marker.x > 0 && web.marker.x < web.size.w && web.marker.y > 0 && web.marker.y < web.size.h, web);
  }
  const { guidance: { heading } } = await w.app.state();
  const { player } = await w.untilWeb((s) => s.player && turn(heading.body, s.player.heading) < 20
    && turn(heading.camera, s.player.camera_heading) < 20, 1500, 'arrow and camera heading');
  t.check('the arrow turns with the character', turn(heading.body, player.heading) < 20, { heading, player });
  t.check('the view cone turns with the camera', turn(heading.camera, player.camera_heading) < 20, { heading, player });
}

const turn = (a, b) => Math.abs(((a - b + 540) % 360) - 180);
