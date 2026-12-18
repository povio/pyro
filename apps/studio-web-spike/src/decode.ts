// Message parsing and tile decoding, shared by the main thread and the decode worker.
export const ENC = { raw: 0, rle: 1, png: 2, deflate: 3 } as const;
export interface Header { flags: number; frame: number; seq: number; w: number; h: number; tiles: number; tag: number; causeUs: number; recvToSinkUs: number; encodeUs: number }
export interface Tile { x: number; y: number; w: number; h: number; data?: Uint8ClampedArray; bmp?: ImageBitmap; wire: number }
export interface Decoded { header: Header; tiles: Tile[]; bytes: number; tDecodeMs: number }

export function parseHeader(buf: ArrayBuffer): Header {
  const v = new DataView(buf);
  if (v.getUint32(0, true) !== 0x54535950) throw new Error("bad magic");
  return { flags: v.getUint16(6, true), frame: v.getUint32(8, true), seq: v.getUint32(12, true), w: v.getUint32(16, true), h: v.getUint32(20, true), tiles: v.getUint32(24, true), tag: v.getUint32(28, true), causeUs: v.getUint32(32, true), recvToSinkUs: v.getUint32(36, true), encodeUs: v.getUint32(40, true) };
}

export function rleDecode(src: Uint8Array, w: number, h: number): Uint8ClampedArray {
  const out = new Uint8ClampedArray(w * h * 4);
  const o32 = new Uint32Array(out.buffer);
  let o = 0, i = 0;
  const n = src.length;
  while (o < n) {
    const kind = src[o++];
    let len = 0, shift = 0, b;
    do { b = src[o++]; len |= (b & 0x7f) << shift; shift += 7; } while (b & 0x80);
    if (kind === 0) { out.set(src.subarray(o, o + len * 4), i * 4); o += len * 4; }
    else if (kind === 1) o32.copyWithin(i, i - w, i - w + len);
    else o32.fill(o32[i - 1], i, i + len);
    i += len;
  }
  return out;
}

async function inflateRaw(src: Uint8Array): Promise<Uint8Array> {
  const ds = new DecompressionStream("deflate-raw");
  const stream = new Blob([src]).stream().pipeThrough(ds);
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

/** Decodes every tile. `wantBitmap`: PNG tiles stay ImageBitmaps (no pixel readback). */
export async function decodeMessage(buf: ArrayBuffer): Promise<Decoded> {
  const t0 = performance.now();
  const header = parseHeader(buf);
  const v = new DataView(buf);
  const tiles: Tile[] = [];
  let o = 48;
  for (let t = 0; t < header.tiles; t++) {
    const x = v.getUint32(o, true), y = v.getUint32(o + 4, true), w = v.getUint32(o + 8, true), h = v.getUint32(o + 12, true);
    const enc = v.getUint32(o + 16, true), len = v.getUint32(o + 20, true);
    o += 24;
    const tile: Tile = { x, y, w, h, wire: len };
    if (enc === ENC.raw) tile.data = new Uint8ClampedArray(buf, o, len);
    else if (enc === ENC.rle) tile.data = rleDecode(new Uint8Array(buf, o, len), w, h);
    else if (enc === ENC.deflate) { const px = await inflateRaw(new Uint8Array(buf, o, len)); tile.data = new Uint8ClampedArray(px.buffer, px.byteOffset, px.length); }
    else tile.bmp = await createImageBitmap(new Blob([new Uint8Array(buf, o, len)], { type: "image/png" }), { premultiplyAlpha: "none", colorSpaceConversion: "none" });
    tiles.push(tile);
    o += (len + 3) & ~3;
  }
  return { header, tiles, bytes: buf.byteLength, tDecodeMs: performance.now() - t0 };
}
