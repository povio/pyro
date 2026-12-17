import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import { resolveBinary } from '../binary.js';

/** Reads pixel `[width, height]` from a PNG or JPEG file without external tools. */
export function imageSize(filePath: string): [number, number] {
  const buf = fs.readFileSync(filePath);
  // PNG: 8-byte signature + IHDR chunk (width at 16..20, height at 20..24 BE).
  if (buf.length >= 24 && buf[0] === 0x89 && buf[1] === 0x50 && buf[2] === 0x4e && buf[3] === 0x47) {
    return [buf.readUInt32BE(16), buf.readUInt32BE(20)];
  }
  // JPEG: scan SOF0..SOF3 / SOF5..SOF7 / SOF9..SOF11 / SOF13..SOF15 markers.
  if (buf.length >= 4 && buf[0] === 0xff && buf[1] === 0xd8) {
    let i = 2;
    while (i + 3 < buf.length) {
      if (buf[i] !== 0xff) {
        i++;
        continue;
      }
      while (i < buf.length && buf[i] === 0xff) i++;
      if (i >= buf.length) break;
      const marker = buf[i++];
      if (marker === 0xd8 || marker === 0xd9 || marker === 0x00 || (marker >= 0xd0 && marker <= 0xd7)) continue;
      if (i + 1 >= buf.length) break;
      const segLen = buf.readUInt16BE(i);
      const isSof =
        (marker >= 0xc0 && marker <= 0xc3) ||
        (marker >= 0xc5 && marker <= 0xc7) ||
        (marker >= 0xc9 && marker <= 0xcb) ||
        (marker >= 0xcd && marker <= 0xcf);
      if (isSof && i + 7 <= buf.length) {
        return [buf.readUInt16BE(i + 5), buf.readUInt16BE(i + 3)];
      }
      i += segLen;
    }
  }
  throw new Error(`Unsupported or corrupt image (expected PNG or JPEG): ${filePath}`);
}

interface ParsedWav {
  audioFormat: number;
  channels: number;
  sampleRate: number;
  bitsPerSample: number;
  byteRate: number;
  blockAlign: number;
  pcm: Buffer;
}

function parseWav(filePath: string): ParsedWav {
  const buf = fs.readFileSync(filePath);
  if (buf.length < 12 || buf.toString('ascii', 0, 4) !== 'RIFF' || buf.toString('ascii', 8, 12) !== 'WAVE') {
    throw new Error(`Not a valid RIFF/WAVE file: ${filePath}`);
  }
  let audioFormat = 0;
  let channels = 0;
  let sampleRate = 0;
  let bitsPerSample = 0;
  let byteRate = 0;
  let blockAlign = 0;
  let pcm: Buffer | undefined;

  let offset = 12;
  while (offset + 8 <= buf.length) {
    const id = buf.toString('ascii', offset, offset + 4);
    const size = buf.readUInt32LE(offset + 4);
    const bodyStart = offset + 8;
    const bodyEnd = Math.min(buf.length, bodyStart + size);
    if (id === 'fmt ' && size >= 16) {
      audioFormat = buf.readUInt16LE(bodyStart);
      if (audioFormat === 0xfffe && size >= 40) {
        audioFormat = buf.readUInt16LE(bodyStart + 24);
      }
      channels = buf.readUInt16LE(bodyStart + 2);
      sampleRate = buf.readUInt32LE(bodyStart + 4);
      byteRate = buf.readUInt32LE(bodyStart + 8);
      blockAlign = buf.readUInt16LE(bodyStart + 12);
      bitsPerSample = buf.readUInt16LE(bodyStart + 14);
    } else if (id === 'data') {
      pcm = buf.subarray(bodyStart, bodyEnd);
    }
    offset = bodyStart + size + (size & 1);
  }
  if (!audioFormat || !byteRate || !pcm) {
    throw new Error(`Incomplete WAV chunks in ${filePath}`);
  }
  return { audioFormat, channels, sampleRate, bitsPerSample, byteRate, blockAlign, pcm };
}

function writePcmWav(
  outPath: string,
  sampleRate: number,
  channels: number,
  bitsPerSample: number,
  pcm: Buffer,
  audioFormat = 1,
): void {
  const blockAlign = (channels * bitsPerSample) >> 3;
  const byteRate = sampleRate * blockAlign;
  const header = Buffer.alloc(44);
  header.write('RIFF', 0, 'ascii');
  header.writeUInt32LE(36 + pcm.length, 4);
  header.write('WAVE', 8, 'ascii');
  header.write('fmt ', 12, 'ascii');
  header.writeUInt32LE(16, 16);
  header.writeUInt16LE(audioFormat, 20);
  header.writeUInt16LE(channels, 22);
  header.writeUInt32LE(sampleRate, 24);
  header.writeUInt32LE(byteRate, 28);
  header.writeUInt16LE(blockAlign, 32);
  header.writeUInt16LE(bitsPerSample, 34);
  header.write('data', 36, 'ascii');
  header.writeUInt32LE(pcm.length, 40);
  fs.writeFileSync(outPath, Buffer.concat([header, pcm]));
}

/** Reads exact duration of a WAV file in seconds. */
export function wavDuration(filePath: string): number {
  const w = parseWav(filePath);
  const d = w.pcm.length / w.byteRate;
  if (!Number.isFinite(d) || d <= 0) {
    throw new Error(`Invalid WAV duration for ${filePath}`);
  }
  return d;
}

/** Writes a silent 16-bit mono PCM WAV of `durationSec` seconds. */
export function writeSilentWav(outPath: string, durationSec: number, sampleRate = 24000): void {
  const frames = Math.max(1, Math.round(durationSec * sampleRate));
  writePcmWav(outPath, sampleRate, 1, 16, Buffer.alloc(frames * 2));
}

/** Concatenates multiple PCM WAV files with `gapSec` seconds of silence between them. */
export function concatWavsWithGap(partPaths: string[], gapSec: number, outWav: string): void {
  if (partPaths.length === 1) {
    fs.copyFileSync(partPaths[0], outWav);
    return;
  }
  const parsed = partPaths.map(parseWav);
  const first = parsed[0];
  for (let i = 1; i < parsed.length; i++) {
    const p = parsed[i];
    if (
      p.audioFormat !== first.audioFormat ||
      p.sampleRate !== first.sampleRate ||
      p.channels !== first.channels ||
      p.bitsPerSample !== first.bitsPerSample
    ) {
      throw new Error(
        `WAV format mismatch in ${partPaths[i]}: expected format=${first.audioFormat} ${first.sampleRate}Hz ${first.channels}ch ${first.bitsPerSample}bit, got format=${p.audioFormat} ${p.sampleRate}Hz ${p.channels}ch ${p.bitsPerSample}bit`,
      );
    }
  }
  const gapFrames = Math.max(0, Math.round(gapSec * first.sampleRate));
  const gapBuf = Buffer.alloc(gapFrames * first.blockAlign, first.audioFormat === 1 && first.bitsPerSample === 8 ? 0x80 : 0);
  const chunks: Buffer[] = [];
  for (let i = 0; i < parsed.length; i++) {
    chunks.push(parsed[i].pcm);
    if (i < parsed.length - 1 && gapBuf.length > 0) chunks.push(gapBuf);
  }
  writePcmWav(outWav, first.sampleRate, first.channels, first.bitsPerSample, Buffer.concat(chunks), first.audioFormat);
}

/** Reads duration of any audio file using pure TS for WAV or `pyro audio-duration` for MP3/AAC/etc. */
export function audioDuration(filePath: string, pyroBin?: string): number {
  if (filePath.toLowerCase().endsWith('.wav')) {
    return wavDuration(filePath);
  }
  const bin = pyroBin ?? resolveBinary();
  const out = execFileSync(bin, ['audio-duration', filePath], {
    stdio: ['ignore', 'pipe', 'pipe'],
    encoding: 'utf8',
  });
  const d = Number(out.trim());
  if (!Number.isFinite(d) || d <= 0) {
    throw new Error(`Unable to read audio duration for ${filePath}`);
  }
  return d;
}
