/** Addresses: Demo is a mode of a workspace, and an address from when demos were Design's Tours still opens the same demo. */
import { describe, expect, test } from 'bun:test';
import { MODES, format, movedAddress, parse } from './router';

describe('the Demo mode', () => {
  test('is a mode of a workspace, between Test and Backend', () => {
    expect(MODES).toEqual(['overview', 'build', 'design', 'test', 'demo', 'backend']);
    expect(parse('#/p/acme-web/w/acme-142/demo/upgrade-to-pro?step=s2')).toEqual({ project: 'acme-web', w: 'acme-142', mode: 'demo', sub: ['upgrade-to-pro'], params: { step: 's2' } });
    expect(format({ project: 'acme-web', w: 'main', mode: 'demo', sub: [], params: {} })).toBe('#/p/acme-web/w/main/demo');
  });
  test('an old design/tours address opens the same demo in Demo', () => {
    expect(parse('#/p/acme-web/w/acme-142/design/tours/upgrade-to-pro?step=s2&play=1')).toEqual({ project: 'acme-web', w: 'acme-142', mode: 'demo', sub: ['upgrade-to-pro'], params: { step: 's2', play: '1' } });
    expect(parse('#/p/acme-web/w/main/design/tours')).toMatchObject({ w: 'main', mode: 'demo', sub: [] });
    expect(movedAddress('#/p/acme-web/w/main/design/tours?folder=Onboarding')).toBe('#/p/acme-web/w/main/demo?folder=Onboarding');
    // Everything else in Design stays where it is.
    expect(movedAddress('#/p/acme-web/w/main/design')).toBeUndefined();
    expect(movedAddress('#/p/acme-web/w/main/design/variants')).toBeUndefined();
    expect(movedAddress('#/p/acme-web/w/main/design/toursx')).toBeUndefined();
    expect(parse('#/p/acme-web/w/main/design?screen=%2Fpricing')).toMatchObject({ mode: 'design', sub: [], params: { screen: '/pricing' } });
  });
});
