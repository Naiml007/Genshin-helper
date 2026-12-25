import { playArrivals } from '../lib/arrivals.mjs';

export const id = 'arrive-submaps-chasm';
export const title = 'Dịch chuyển trong bản đồ phụ 36 rồi sang Vực Đá Sâu (bản đồ 9)';
export const covers = ['play:teleport', 'play:submap'];
export const world = { session: 'sess_20261127_081956', mapId: 36, frames: 'full' };

export const run = (w, t) => playArrivals(w, t, world.session, [688, 908]);
