import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import vm from 'node:vm';

import { findChrome, launchBrowser } from '../lib/cdp.mjs';
import {
  DEFAULT_THROTTLE,
  OBSERVER_JS,
  networkThrottle,
  parseNetworkFlags,
  scaleThrottle,
  throttleFromProfile,
  throttleId,
  timedRun,
} from '../lib/measure.mjs';
import { startServer } from '../lib/serve.mjs';

test('browser timing keeps more than 60 resources, including a tiny preload facade', async (t) => {
  try {
    findChrome();
  } catch {
    t.skip('Chrome/Edge is not installed');
    return;
  }
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'metrics-requests-'));
  for (let i = 0; i < 85; i++) {
    fs.writeFileSync(path.join(dir, `module-${i}.js`), `export default ${i};`);
  }
  fs.writeFileSync(path.join(dir, 'facade.js'), 'import "./module-0.js";');
  fs.writeFileSync(
    path.join(dir, 'entry.js'),
    Array.from({ length: 85 }, (_, i) => `import "./module-${i}.js";`).join('\n') +
      '\ndocument.body.innerHTML = "<h1>Synthetic load test</h1>";',
  );
  fs.writeFileSync(
    path.join(dir, 'index.html'),
    '<!doctype html><link rel="modulepreload" href="/facade.js"><script type="module" src="/entry.js"></script><body></body>',
  );
  const server = await startServer(dir);
  const browser = await launchBrowser({ profileDir: path.join(dir, 'chrome-profile') });
  t.after(async () => {
    await browser.close();
    await server.close();
    fs.rmSync(dir, { recursive: true, force: true });
  });
  const result = await timedRun(browser.cdp, { url: `${server.origin}/`, settleMs: 100 });
  assert.ok(result.resources.length >= 87);
  assert.equal(result.resourceDetailsComplete, true);
  const facade = result.resources.find((r) => r.name === '/facade.js');
  // Chrome versions differ: a modulepreload can report "other" here. Preserve
  // the browser's value and use the CDP source location as separate evidence.
  assert.ok(['link', 'other'].includes(facade.initiatorType));
  assert.equal(facade.type, 'script');
  assert.ok(facade.initiator.type);
  assert.equal(facade.networkEvidence, 'matched');
  assert.equal(typeof facade.requestPriority.initial, 'string');
  assert.equal(typeof facade.requestPriority.last, 'string');
  assert.ok(Array.isArray(facade.requestPriority.changes));
  assert.ok(facade.bytes > 0 && facade.bytes < 100);
  assert.equal('headers' in facade.initiator, false);
  assert.equal(result.lcpElement.text, 'Synthetic load test');
});

test('networkThrottle converts Mbit/s (SI) to CDP bytes per second and keeps the upload ratio', () => {
  const t = networkThrottle(DEFAULT_THROTTLE, { bandwidthMbps: 26, rttMs: 120, cpuRate: 1 });
  assert.equal(t.downloadBps, 3_250_000);
  assert.equal(t.uploadBps, Math.round((3_250_000 * 94_000) / 200_000));
  assert.equal(t.latencyMs, 120);
  assert.equal(t.cpuRate, 1);
  assert.deepEqual(t.network, { bandwidthMbps: 26, rttMs: 120, cpuRate: 1 });
});

test('parseNetworkFlags fills the default RTT and CPU and rejects misuse', () => {
  assert.equal(parseNetworkFlags({}), null);
  assert.deepEqual(parseNetworkFlags({ bandwidth: '26' }), {
    bandwidthMbps: 26,
    rttMs: DEFAULT_THROTTLE.latencyMs,
    cpuRate: DEFAULT_THROTTLE.cpuRate,
  });
  assert.deepEqual(parseNetworkFlags({ bandwidth: '26', rtt: '120', cpu: '1' }), {
    bandwidthMbps: 26,
    rttMs: 120,
    cpuRate: 1,
  });
  assert.throws(() => parseNetworkFlags({ rtt: '120' }), /pass --bandwidth/);
  assert.throws(() => parseNetworkFlags({ cpu: '1' }), /pass --bandwidth/);
  assert.throws(
    () => parseNetworkFlags({ bandwidth: '26', 'net-scale': '8' }),
    /one of --bandwidth or --net-scale/,
  );
  for (const bad of [
    { bandwidth: '0' },
    { bandwidth: 'fast' },
    { bandwidth: '26', rtt: '-1' },
    { bandwidth: '26', cpu: '0.5' },
  ]) {
    assert.throws(() => parseNetworkFlags(bad), /must be a number/, JSON.stringify(bad));
  }
});

test('throttleId gives one identity to a throttle, its pinned profile and a saved state', () => {
  const network = { bandwidthMbps: 26, rttMs: 120, cpuRate: 1 };
  const id = 'bw 26Mbit/s rtt 120ms cpu 1x';
  assert.equal(throttleId(networkThrottle(DEFAULT_THROTTLE, network)), id);
  assert.equal(throttleId({ schemaVersion: 1, network, source: 'flag' }), id);
  assert.equal(throttleId({ runs: 5, network, metrics: {} }), id);
  assert.equal(throttleId(throttleFromProfile({ network })), id);
  // Net-scale identities keep their old spelling (parity manifests store it).
  assert.equal(throttleId(scaleThrottle(DEFAULT_THROTTLE, 8)), 'net x8');
  assert.equal(throttleId({ netScale: 8 }), 'net x8');
  assert.equal(throttleId({ runs: 5, metrics: {} }), 'net x1');
  assert.equal(throttleId(null), 'unthrottled');
  assert.deepEqual(throttleFromProfile({ netScale: 8 }), scaleThrottle(DEFAULT_THROTTLE, 8));
});

/** Run the injected observer on synthetic layout shifts and return its CLS. */
function clsOf(shifts) {
  const window = {};
  class PerformanceObserver {
    constructor(callback) {
      this.callback = callback;
    }
    observe({ type }) {
      if (type !== 'layout-shift') return;
      // One callback per entry: a session window must continue across callbacks.
      for (const [startTime, value, hadRecentInput = false] of shifts) {
        this.callback({ getEntries: () => [{ startTime, value, hadRecentInput }] });
      }
    }
  }
  const performance = { setResourceTimingBufferSize() {}, addEventListener() {} };
  vm.runInNewContext(OBSERVER_JS, { window, performance, PerformanceObserver });
  return window.__perfMetrics.cls;
}

test('CLS is the largest session window, not the sum of all layout shifts', () => {
  assert.equal(clsOf([]), 0);
  // Less than 1s apart: one window.
  assert.equal(
    clsOf([
      [0, 0.25],
      [999, 0.25],
    ]),
    0.5,
  );
  // A gap of 1s starts a new window. The largest one counts, first or last.
  assert.equal(
    clsOf([
      [0, 0.25],
      [1000, 0.25],
    ]),
    0.25,
  );
  assert.equal(
    clsOf([
      [0, 0.5],
      [2000, 0.125],
      [2100, 0.125],
    ]),
    0.5,
  );
  assert.equal(
    clsOf([
      [0, 0.125],
      [2000, 0.25],
      [2100, 0.25],
    ]),
    0.5,
  );
  // Continuous shifts: a window lasts less than 5s, then a new one starts.
  const continuous = Array.from({ length: 20 }, (_, i) => [i * 500, 0.125]);
  assert.equal(clsOf(continuous), 1.25);
  // A shift after user input does not count and does not extend a window.
  assert.equal(
    clsOf([
      [0, 0.25],
      [900, 0.5, true],
      [1800, 0.25],
    ]),
    0.25,
  );
});

test('browser timing reports the largest layout shift window of a page', async (t) => {
  try {
    findChrome();
  } catch {
    t.skip('Chrome/Edge is not installed');
    return;
  }
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'metrics-cls-'));
  // The same block shifts once in one page, and twice, more than 1s apart, in the other.
  const write = (file, extra) =>
    fs.writeFileSync(
      path.join(dir, file),
      `<!doctype html><style>body { margin: 0 } #block { height: 300px }</style>
<div id="spacer"></div><h1 id="block">Shifting block</h1>
<script>
  const grow = (px) => { document.getElementById('spacer').style.height = px + 'px'; };
  setTimeout(() => grow(100), 500);
  ${extra}
</script>`,
    );
  write('once.html', '');
  write('twice.html', 'setTimeout(() => grow(200), 2000);');
  const server = await startServer(dir);
  const browser = await launchBrowser({ profileDir: path.join(dir, 'chrome-profile') });
  t.after(async () => {
    await browser.close();
    await server.close();
    fs.rmSync(dir, { recursive: true, force: true });
  });
  const measure = (file) =>
    timedRun(browser.cdp, { url: `${server.origin}/${file}`, settleMs: 3000 });
  const once = await measure('once.html');
  const twice = await measure('twice.html');
  assert.ok(once.cls > 0, 'the page must shift');
  // Both shifts have the same size, so the sum would be 2x the largest window.
  assert.ok(
    Math.abs(twice.cls - once.cls) < once.cls * 0.1,
    `CLS with 2 shifts is ${twice.cls}, with 1 shift ${once.cls}`,
  );
});
