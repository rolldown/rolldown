import { rolldown } from 'rolldown';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect, test } from 'vitest';

// A client and an SSR build of one app used to overwrite one report folder. Each output
// folder now has its own report under `node_modules/.rolldown/report/<output dir>`.
test('report mode writes one report folder per output folder', async () => {
  const cwd = mkdtempSync(join(tmpdir(), 'rolldown-report-dir-'));
  const sources = { client: 'console.log("client");', server: 'export const render = () => 1;' };
  try {
    for (const [name, dir] of [
      ['client', 'dist/client'],
      ['server', 'dist/server'],
      ['client', undefined],
    ]) {
      const bundle = await rolldown({
        cwd,
        input: { [name]: name },
        devtools: { mode: 'report' },
        plugins: [
          {
            name: 'virtual',
            resolveId: (id) => (id in sources ? id : null),
            load: (id) => sources[id],
          },
        ],
      });
      await bundle.write({ dir });
      await bundle.close();
    }
    const report = (dir) => join(cwd, 'node_modules/.rolldown/report', dir, 'metrics.json');
    const chunks = (dir) =>
      JSON.parse(readFileSync(report(dir), 'utf8')).chunks.largest.map((chunk) => chunk.file);
    expect(chunks('dist/client')).toEqual(['client.js']);
    expect(chunks('dist/server')).toEqual(['server.js']);
    // Without `dir`, the output folder is Rolldown's default `dist`.
    expect(chunks('dist')).toEqual(['client.js']);
    expect(existsSync(join(cwd, 'node_modules/.rolldown/report/metrics.json'))).toBe(false);
  } finally {
    rmSync(cwd, { recursive: true, force: true });
  }
});

// A no-op call returned nothing or the code unchanged. A call that the hook filter skips never
// runs the handler, so the report leaves it out.
test('report mode counts no-op calls and leaves out calls that the filter skips', async () => {
  const cwd = mkdtempSync(join(tmpdir(), 'rolldown-report-noop-'));
  const sources = { entry: 'import "dep"; console.log(1);', dep: 'console.log(2);' };
  const never = /__never_matches__/;
  try {
    const bundle = await rolldown({
      cwd,
      input: 'entry',
      devtools: { mode: 'report' },
      plugins: [
        // First, so that its `resolveId` and `load` are asked before `virtual` answers.
        {
          name: 'filtered',
          resolveId: { filter: { id: never }, handler: () => 'x' },
          load: { filter: { id: never }, handler: () => '' },
          transform: { filter: { id: never }, handler: (code) => `${code};` },
          renderChunk: { filter: { code: never }, handler: (code) => `${code};` },
        },
        {
          name: 'virtual',
          resolveId: (id) => (id in sources ? id : null),
          load: (id) => sources[id],
        },
        { name: 'same-code', transform: (code) => code },
        // A result without `code` keeps the code unchanged.
        { name: 'no-code', transform: () => ({ map: null }) },
        { name: 'changes-dep', transform: (code, id) => (id === 'dep' ? `${code}\n// dep` : null) },
      ],
    });
    await bundle.write({ dir: 'dist' });
    await bundle.close();
    const metrics = JSON.parse(
      readFileSync(join(cwd, 'node_modules/.rolldown/report/dist/metrics.json'), 'utf8'),
    );
    const transform = (name) => metrics.plugins.find((p) => p.name === name).hooks.transform;
    // The runtime module also goes through `transform`, so count at least the two sources.
    const { calls } = transform('same-code');
    expect(calls).toBeGreaterThanOrEqual(2);
    const timed = { ms: expect.any(Number), jsSelfMs: expect.any(Number) };
    expect(transform('same-code')).toEqual({ calls, ...timed, noopCalls: calls });
    expect(transform('no-code')).toEqual({ calls, ...timed, noopCalls: calls });
    expect(transform('changes-dep')).toEqual({ calls, ...timed, noopCalls: calls - 1 });
    expect(metrics.plugins.map((p) => p.name)).not.toContain('filtered');
  } finally {
    rmSync(cwd, { recursive: true, force: true });
  }
});

// The start-to-end time of a hook call also counts the wait for the JS thread. JS self time is
// what the call ran on it, also after an `await`: a plugin that keeps the thread busy shows the
// time, and one that only awaits a timer shows almost none.
test('report mode ranks JS plugins by their time on the JS thread', async () => {
  const cwd = mkdtempSync(join(tmpdir(), 'rolldown-report-js-self-'));
  const ids = ['a', 'b', 'c', 'd'];
  const sources = {
    entry: ids.map((id) => `import "${id}";`).join('\n'),
    ...Object.fromEntries(ids.map((id) => [id, `console.log("${id}");`])),
  };
  const busy = (ms) => {
    const end = performance.now() + ms;
    while (performance.now() < end);
  };
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const isLeaf = (id) => ids.includes(id);
  try {
    const bundle = await rolldown({
      cwd,
      input: 'entry',
      devtools: { mode: 'report' },
      plugins: [
        {
          name: 'virtual',
          resolveId: (id) => (id in sources ? id : null),
          load: (id) => sources[id],
        },
        {
          name: 'busy',
          transform: (code, id) => (isLeaf(id) ? (busy(50), null) : null),
        },
        {
          name: 'waiting',
          async transform(code, id) {
            if (isLeaf(id)) await sleep(50);
            return null;
          },
        },
        {
          name: 'busy-after-await',
          async transform(code, id) {
            if (!isLeaf(id)) return null;
            await sleep(5);
            busy(20);
            await Promise.resolve();
            busy(10);
            return null;
          },
        },
      ],
    });
    await bundle.write({});
    await bundle.close();
    const metrics = JSON.parse(
      readFileSync(join(cwd, 'node_modules/.rolldown/report/dist/metrics.json'), 'utf8'),
    );
    const row = (plugin) => metrics.jsSelfHooks.find((r) => r.plugin === plugin);
    expect(metrics.jsSelfHooks[0]).toMatchObject({ plugin: 'busy', hook: 'transform' });
    expect(row('busy').jsSelfMs).toBeGreaterThanOrEqual(4 * 50);
    // The waiting plugin's calls take longer from start to end than they ran.
    expect(row('waiting').ms).toBeGreaterThanOrEqual(4 * 50);
    expect(row('waiting').jsSelfMs).toBeLessThan(4 * 10);
    // The work after each `await` is charged to the call.
    expect(row('busy-after-await').jsSelfMs).toBeGreaterThanOrEqual(4 * 30);
    expect(row('busy-after-await').jsSelfMs).toBeLessThan(4 * 30 + 4 * 15);
    // `plugins` carries the same number per hook.
    expect(metrics.plugins.find((p) => p.name === 'busy').hooks.transform.jsSelfMs).toBe(
      row('busy').jsSelfMs,
    );
    // The runtime module also goes through `transform`.
    expect(metrics.jsSelfTransformHotspots.length).toBeGreaterThanOrEqual(5);
    // One JS thread: the calls' JS self time cannot exceed the build's wall time.
    const selfTotal = metrics.metrics['plugins.js_self_time_ms'];
    expect(selfTotal).toBeGreaterThanOrEqual(4 * 80);
    expect(selfTotal).toBeLessThanOrEqual(metrics.metrics['build.total_ms']);
  } finally {
    rmSync(cwd, { recursive: true, force: true });
  }
});
