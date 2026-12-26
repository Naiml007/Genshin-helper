import { playArrivals } from '../lib/arrivals.mjs';

export const id = 'arrive-cave-layers-submap';
export const title = 'Dịch chuyển tiếp trong bản đồ phụ 34 sau khi rời hang nhiều tầng';
export const covers = ['play:teleport', 'play:cave'];
export const world = { session: 'sess_20261127_210703', mapId: 34, frames: 'full' };

export const run = (w, t) => playArrivals(w, t, world.session, [733]);
