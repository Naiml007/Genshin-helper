// Reads the pixels of a screenshot without spawning a tool, fast enough for 30 Hz sampling.
import { inflateSync } from 'node:zlib';

/** Decodes an 8-bit RGB/RGBA PNG (as screenshots are) into `{ width, height, bpp, data }`. */
export function decodePngRgb(pngBuf) {
  const width = pngBuf.readUInt32BE(16);
  const height = pngBuf.readUInt32BE(20);
  const colorType = pngBuf[25];
  const bpp = colorType === 6 ? 4 : 3;
  const idats = [];
  let off = 8;
  while (off < pngBuf.length) {
    const len = pngBuf.readUInt32BE(off);
    const type = pngBuf.toString('ascii', off + 4, off + 8);
    if (type === 'IDAT') idats.push(pngBuf.subarray(off + 8, off + 8 + len));
    if (type === 'IEND') break;
    off += 12 + len;
  }
  const raw = inflateSync(Buffer.concat(idats));
  const stride = width * bpp;
  const out = Buffer.alloc(height * stride);
  const paeth = (a, b, c) => {
    const p = a + b - c;
    const pa = Math.abs(p - a), pb = Math.abs(p - b), pc = Math.abs(p - c);
    return (pa <= pb && pa <= pc) ? a : (pb <= pc ? b : c);
  };
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (stride + 1)];
    const src = y * (stride + 1) + 1;
    const dst = y * stride;
    for (let x = 0; x < stride; x++) {
      const a = x >= bpp ? out[dst + x - bpp] : 0;
      const b = y > 0 ? out[dst - stride + x] : 0;
      const c = (x >= bpp && y > 0) ? out[dst - stride + x - bpp] : 0;
      const v = raw[src + x];
      out[dst + x] = (filter === 0 ? v : filter === 1 ? v + a : filter === 2 ? v + b : filter === 3 ? v + ((a + b) >> 1) : v + paeth(a, b, c)) & 0xff;
    }
  }
  return { width, height, bpp, data: out };
}
