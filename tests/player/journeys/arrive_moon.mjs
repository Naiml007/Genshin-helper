import { playArrivals } from '../lib/arrivals.mjs';

export const id = 'arrive-moon';
export const title = 'Từ Mặt Trăng về Teyvat rồi dịch chuyển tiếp';
export const covers = ['play:teleport', 'play:submap'];
export const world = { session: 'sess_20261127_011805', mapId: 40, frames: 'full' };

export const run = (w, t) => playArrivals(w, t, world.session, [268, 700]);
