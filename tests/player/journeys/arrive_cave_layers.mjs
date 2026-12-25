import { playArrivals } from '../lib/arrivals.mjs';

export const id = 'arrive-cave-layers';
export const title = 'Dịch chuyển vào hang nhiều tầng (bản đồ 2) rồi sang bản đồ phụ 34';
export const covers = ['play:teleport', 'play:cave'];
export const world = { session: 'sess_20261127_210703', mapId: 2, frames: 'full' };

export const run = (w, t) => playArrivals(w, t, world.session, [81, 473]);
