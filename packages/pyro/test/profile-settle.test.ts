// `profile()` against `serve --fork` polls `Pyro.preparedProfileStatus` until
// the setup ran: how often it asks is how late it can resolve. A stand-in
// server (no browser) counts the polls of a profile that stays `booting`.
import { afterAll, beforeAll, expect, test } from 'bun:test';
import { Pyro, check, css } from '../src/index';

const BOOTING_MS = 200;
let polls = 0;
let registeredAt = 0;
let server: ReturnType<typeof Bun.serve>;
beforeAll(() => {
  server = Bun.serve({
    port: 0,
    fetch(req, s) {
      return s.upgrade(req) ? undefined : new Response('', { status: 400 });
    },
    websocket: {
      message(ws, text) {
        const { id, method } = JSON.parse(String(text));
        let result: object = {};
        if (method === 'Pyro.capabilities') result = { fork: true, sharedProfiles: false };
        if (method === 'Pyro.registerPreparedPage') {
          registeredAt = performance.now();
          result = { profileId: 0, state: 'booting' };
        }
        if (method === 'Pyro.preparedProfileStatus') {
          const booting = performance.now() - registeredAt < BOOTING_MS;
          if (booting) polls++;
          result = { state: booting ? 'booting' : 'ready' };
        }
        ws.send(JSON.stringify({ id, result }));
      },
    },
  });
});
afterAll(() => server.stop(true));

test('profile() keeps asking for a booting profile every few ms, not at a pace that backs off to 50 ms', async () => {
  const lp = await Pyro.connect(`ws://127.0.0.1:${server.port}/`);
  try {
    await lp.profile('app', { url: 'http://127.0.0.1/', setup: [check(css('#ready')).visible()] });
    // Pauses of 1, 2, 4, then 5 ms: about 40 polls in 200 ms. Backing off
    // to 50 ms (5, 10, 20, 40, 50…) asks 6 times, and resolves up to 50 ms late.
    expect(polls).toBeGreaterThanOrEqual(15);
  } finally {
    lp.close();
  }
});
