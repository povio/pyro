import { afterAll, describe, expect, test } from 'bun:test';
import { execFileSync, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { formatSrtTime, imageSize, parseSrt, parseVideoScript, renderVideo, splitSentences, ttsCacheKey, wavDuration, writeSilentWav } from '../src/video/index.js';
import { main as videoCliMain } from '../src/video/cli.js';

const hasFfprobe = spawnSync('ffprobe', ['-version'], { stdio: 'ignore' }).status === 0;
const pyroBin = process.env.PYRO_BIN;
const hasPyroBin = Boolean(pyroBin && fs.existsSync(pyroBin));

const tmpDirs: string[] = [];
function makeTmpDir(): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pyro-video-test-'));
  tmpDirs.push(dir);
  return dir;
}

afterAll(() => {
  for (const dir of tmpDirs) {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

describe('video script, media, & TTS helpers', () => {
  test('parseVideoScript accepts compact array format (feature-video compatible)', () => {
    const script = parseVideoScript([
      { card: 'Position Groups', sub: 'Overview', text: 'Intro sentence.' },
      { shot: 's1', region: [100, 200, 900, 600], radius: 48, step: '1 · Overview', text: 'First step. Second sentence.' },
    ]);
    expect(script.scenes).toHaveLength(2);
    expect(script.scenes[0].card).toBe('Position Groups');
    expect(script.scenes[1].radius).toBe(48);
  });

  test('parseVideoScript accepts full object format with live URL capture', () => {
    const script = parseVideoScript({
      title: 'Demo',
      resolution: 'qhd',
      fps: 30,
      drift: 0,
      workers: 4,
      theme: { background: '#0f172a', accent: '#38bdf8' },
      tts: { provider: 'kokoro', speed: 1.28 },
      scenes: [
        { card: 'Intro', logo: 'logo.png', text: 'Welcome.' },
        { url: 'http://127.0.0.1:3000/app', selector: '.card', step: '1 · Card', text: 'Look at the card.' },
      ],
    });
    expect(script.resolution).toBe('qhd');
    expect(script.drift).toBe(0);
    expect(script.workers).toBe(4);
    expect(script.theme?.accent).toBe('#38bdf8');
    expect(script.scenes[0].logo).toBe('logo.png');
    expect(script.scenes[1].selector).toBe('.card');
  });

  test('parseVideoScript rejects invalid inputs', () => {
    expect(() => parseVideoScript([])).toThrow(/non-empty/);
    expect(() => parseVideoScript([{ shot: 's1', text: 'Missing region' }])).toThrow(/region/);
    expect(() => parseVideoScript([{ shot: 's1', region: [100, 100, 50, 200], text: 'Bad box' }])).toThrow(/x1 > x0/);
    expect(() => parseVideoScript({ resolution: '8k', scenes: [{ card: 'A', text: 'Hi' }] })).toThrow(/resolution/);
  });

  test('splitSentences, formatSrtTime, parseSrt, and ttsCacheKey', () => {
    expect(splitSentences('First sentence. Second one! Is it fast? Yes.')).toEqual([
      'First sentence.',
      'Second one!',
      'Is it fast?',
      'Yes.',
    ]);
    expect(formatSrtTime(3661.25)).toBe('01:01:01,250');
    const cues = parseSrt('1\n00:00:00,000 --> 00:00:02,500\nHello world.\n');
    expect(cues).toEqual([{ start: 0, end: 2.5, text: 'Hello world.' }]);
    const k1 = ttsCacheKey('kokoro', 'am_michael', '1.28', 'Hello world.');
    const k2 = ttsCacheKey('kokoro', 'am_michael', '1.28', 'Hello world.');
    const k3 = ttsCacheKey('kokoro', 'am_michael', '1.00', 'Hello world.');
    expect(k1).toBe(k2);
    expect(k1).not.toBe(k3);
  });

  test('pure TS WAV & PNG helpers work without ffprobe', () => {
    const dir = makeTmpDir();
    const wavPath = path.join(dir, 'silent.wav');
    writeSilentWav(wavPath, 1.5, 24000);
    expect(wavDuration(wavPath)).toBeCloseTo(1.5, 2);

    const pngPath = path.join(dir, 'tiny.png');
    const pngHeader = Buffer.alloc(24);
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]).copy(pngHeader, 0);
    pngHeader.writeUInt32BE(13, 8);
    pngHeader.write('IHDR', 12, 'ascii');
    pngHeader.writeUInt32BE(6048, 16);
    pngHeader.writeUInt32BE(3528, 20);
    fs.writeFileSync(pngPath, pngHeader);
    expect(imageSize(pngPath)).toEqual([6048, 3528]);
  });

  test('video CLI --help returns 0', async () => {
    const code = await videoCliMain(['--help']);
    expect(code).toBe(0);
  });
});

describe('video rendering integration (zero ffmpeg)', () => {
  test.skipIf(!hasPyroBin)(
    'renders FHD MP4 natively from live 6K capture with auto selector region/radius',
    async () => {
      const html = `<!doctype html><html><body style="margin:0;width:1512px;height:882px;background:#f1f5f9;font-family:sans-serif">
        <div id="target" style="position:absolute;left:360px;top:180px;width:720px;height:240px;background:#fff;border:2px solid #2563eb;border-radius:12px;padding:24px">
          <h2 style="margin:0 0 8px;color:#0f172a">Live 6K Capture Card</h2>
          <p style="margin:0;color:#475569">Auto-detected region and rounded spotlight radius.</p>
        </div>
      </body></html>`;
      const server = http.createServer((_, res) => {
        res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
        res.end(html);
      });
      await new Promise<void>((r) => server.listen(0, '127.0.0.1', () => r()));
      const { port } = server.address() as { port: number };

      try {
        const dir = makeTmpDir();
        const scriptPath = path.join(dir, 'script.json');
        fs.writeFileSync(
          scriptPath,
          JSON.stringify({
            title: 'Integration Test',
            name: 'integration-fhd',
            resolution: 'fhd',
            fps: 30,
            tts: { provider: 'none' },
            scenes: [
              { card: 'Intro Card', sub: 'Pyro Video Test', text: 'Quick intro card.', duration: 2.5 },
              {
                url: `http://127.0.0.1:${port}/`,
                selector: '#target',
                step: '1 · Target Card',
                text: 'First sentence on the live card. Second sentence while zoomed in.',
                duration: 3.5,
              },
            ],
          }),
        );

        const res = await renderVideo({
          input: scriptPath,
          bin: pyroBin,
          workers: 4,
          drift: 0,
        });

        expect(fs.existsSync(res.outputPath)).toBe(true);
        expect(res.chapters.map((c) => c.title)).toEqual(['Intro', '1. Target Card']);
        expect(res.totalFrames).toBeGreaterThan(150);

        const head = fs.readFileSync(res.outputPath).subarray(4, 8).toString('ascii');
        expect(head).toBe('ftyp');

        if (hasFfprobe) {
          const probe = execFileSync(
            'ffprobe',
            ['-v', 'error', '-show_entries', 'stream=codec_type,codec_name,width,height', '-of', 'json', res.outputPath],
            { encoding: 'utf8' },
          );
          const parsed = JSON.parse(probe) as {
            streams: Array<{ codec_type: string; codec_name?: string; width?: number; height?: number }>;
          };
          const videoStream = parsed.streams.find((s) => s.codec_type === 'video');
          const audioStream = parsed.streams.find((s) => s.codec_type === 'audio');
          expect(videoStream?.codec_name).toBe('h264');
          expect(videoStream?.width).toBe(1920);
          expect(videoStream?.height).toBe(1080);
          expect(audioStream?.codec_name).toBe('opus');
        }
      } finally {
        await new Promise<void>((r) => server.close(() => r()));
      }
    },
    120_000,
  );
});
