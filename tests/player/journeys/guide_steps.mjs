import { difference, guidePhoto, untilReads } from '../lib/pins.mjs';
import { waitUntil } from '../lib/cdp.mjs';
import { untilLeadsTo, untilRead, walk } from '../lib/routes.mjs';

export const id = 'guide-steps';
export const title = 'Dùng bản đồ AppSample: HUD chỉ ghim ở đó, Alt+N mở thẻ và lật từng ảnh gợi ý của cộng đồng';
export const covers = ['hotkey:nav_guide_next'];
// AppSample shows oculi without any click, and its pins carry community photos.
export const world = { session: 'sess_20261127_011306', url: 'https://genshin-impact-map.appsample.com/' };

const COUNT = /(\d+)\s?\/\s?(\d+)[^\d]*Alt \+ N/;

export async function run(w, t) {
  const { app } = w;
  // The page needs a few seconds to load its pins; the player keeps walking.
  for (let i = 0; ; i++) {
    await walk(app, 97, 110);
    if (await untilLeadsTo(app, '', 4000).catch(() => null)) break;
    if (i === 8) throw new Error('the HUD never leads to a pin of the AppSample map');
  }
  t.check('the HUD names the pin in the player language', await untilReads(app, 'nav_hud', 'Băng Thần Đồng'), await app.read('nav_hud'));

  const step = async () => {
    const [, n, all] = await untilRead(app, 'nav_hud', COUNT, 15000, 'which suggestion the card shows');
    return { n: Number(n), all: Number(all) };
  };
  await app.press('alt+h');
  const first = await step();
  t.check('the card starts at the first of several suggestions', first.n === 1 && first.all > 2, first);
  let photo = await waitUntil(() => guidePhoto(w, t.dir), 10000, 100);
  t.check('with a photo', photo);
  for (const want of [2, 3]) {
    const key = await app.press('alt+n');
    t.check('the game never sees alt+n', key.swallowed && key.up_swallowed, key);
    const now = await waitUntil(async () => { const s = await step(); return s.n === want && s; }, 15000, 60);
    t.check(`Alt+N turns to suggestion ${want}`, now, now);
    const next = await waitUntil(async () => { const p = await guidePhoto(w, t.dir); return p && difference(p, photo) > 0.2 && p; }, 8000, 100);
    t.check(`suggestion ${want} has another photo`, next);
    photo = next || photo;
    await t.photo(`suggestion_${want}`);
  }
}
