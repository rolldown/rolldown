import { originalPositionFor, TraceMap } from '@jridgewell/trace-mapping';
import { type Plugin, rolldown, RolldownMagicString } from 'rolldown';
import { describe, expect, onTestFinished, test } from 'vitest';
import { virtualPlugin } from '../src/inline-common-chunks/harness';
import { getOutputChunk } from '../src/utils';

const CONSUMED_RE = /already returned from a `renderChunk` or `renderBundle` hook/;
const INVALID_CODE_RE = /Expected `string \| BindingMagicString`/;

function locate(code: string, text: string) {
  const offset = code.indexOf(text);
  expect(offset, `Could not find ${JSON.stringify(text)} in chunk`).toBeGreaterThanOrEqual(0);
  const lines = code.slice(0, offset).split('\n');
  return { line: lines.length, column: lines.at(-1)!.length };
}

describe('renderChunk and renderBundle RolldownMagicString lifecycle', () => {
  test('returning meta.magicString directly or as { code } consumes it immediately', async () => {
    const stashed: RolldownMagicString[] = [];
    const warnings: string[] = [];

    const build = await rolldown({
      input: './main.js',
      onwarn(warning) {
        warnings.push(warning.code ?? warning.message);
      },
      plugins: [
        virtualPlugin({
          './main.js': 'export const value = parseFloat("1.5");\n',
        }),
        {
          name: 'direct-return',
          renderChunk(_code, _chunk, _options, meta) {
            const ms = meta.magicString!;
            ms.prepend('/* first */\n');
            stashed.push(ms);
            return ms;
          },
        },
        {
          name: 'object-return',
          renderChunk(_code, _chunk, _options, meta) {
            const ms = meta.magicString!;
            ms.prepend('/* second */\n');
            stashed.push(ms);
            return { code: ms };
          },
        },
      ],
    });
    onTestFinished(() => build.close());

    const output = await build.generate({ sourcemap: true });
    expect(warnings).not.toContain('SOURCEMAP_BROKEN');

    const chunk = getOutputChunk(output)[0];
    expect(chunk.code).toContain('/* first */');
    expect(chunk.code).toContain('/* second */');

    const map = new TraceMap(JSON.parse(JSON.stringify(chunk.map)));
    const original = originalPositionFor(map, locate(chunk.code, 'parseFloat'));
    expect(original).toMatchObject({
      source: expect.stringMatching(/main\.js$/),
      line: 1,
      column: 21,
    });

    expect(stashed).toHaveLength(2);
    for (const ms of stashed) {
      expect(() => ms.toString()).toThrow(CONSUMED_RE);
      expect(() => ms.length()).toThrow(CONSUMED_RE);
      expect(() => ms.hasChanged()).toThrow(CONSUMED_RE);
      expect(() => ms.original).toThrow(CONSUMED_RE);
      expect(() => ms.generateMap({})).toThrow(CONSUMED_RE);
      expect(() => ms.append('x')).toThrow(CONSUMED_RE);
      expect(() => ms.overwrite(0, 1, 'x')).toThrow(CONSUMED_RE);
    }
  });

  test('supports { code: ms, map: null }, explicit map, sourcemap: false, and clone()/snip() preservation', async () => {
    const warnings: string[] = [];
    let keptOriginal: RolldownMagicString | undefined;
    let keptSnippedOriginal: RolldownMagicString | undefined;
    let consumedExplicitMap: RolldownMagicString | undefined;

    const clonePlugin: Plugin = {
      name: 'clone-keeps-original-live',
      renderChunk(code) {
        const ms = new RolldownMagicString(code);
        ms.prepend('/* cloned */\n');
        keptOriginal = ms;
        return { code: ms.clone() };
      },
    };
    const snipPlugin: Plugin = {
      name: 'snip-keeps-original-live',
      renderChunk(code) {
        const ms = new RolldownMagicString(code);
        keptSnippedOriginal = ms;
        return { code: ms.snip(0, code.length) };
      },
    };

    const build = await rolldown({
      input: './main.js',
      onwarn(warning) {
        warnings.push(warning.code ?? warning.message);
      },
      plugins: [
        virtualPlugin({
          './main.js': 'export const value = parseFloat("1.5");\n',
        }),
        clonePlugin,
        snipPlugin,
        {
          name: 'explicit-generated-map',
          renderChunk(_code, _chunk, _options, meta) {
            const ms = meta.magicString!;
            ms.prepend('/* explicit-map */\n');
            consumedExplicitMap = ms;
            return { code: ms, map: ms.generateMap({ hires: 'boundary' }) };
          },
        },
      ],
    });
    onTestFinished(() => build.close());

    const output = await build.generate({ sourcemap: true });
    expect(warnings).not.toContain('SOURCEMAP_BROKEN');

    const chunk = getOutputChunk(output)[0];
    expect(chunk.code).toContain('/* cloned */\n');
    expect(chunk.code).toContain('/* explicit-map */\n');

    // Originals stay live because clone()/snip() were returned, while explicit-map return consumes `ms`.
    expect(keptOriginal!.toString()).toContain('/* cloned */\n');
    expect(keptSnippedOriginal!.toString()).toContain('parseFloat');
    expect(() => consumedExplicitMap!.toString()).toThrow(CONSUMED_RE);

    const map = new TraceMap(JSON.parse(JSON.stringify(chunk.map)));
    expect(originalPositionFor(map, locate(chunk.code, 'parseFloat'))).toMatchObject({
      source: expect.stringMatching(/main\.js$/),
      line: 1,
      column: 21,
    });

    // Explicit `map: null` opts out of auto-generating a sourcemap without warning, matches
    // `{ code: string, map: null }`, and still consumes `ms`.
    const nullMapWarnings: string[] = [];
    let consumedNullMap: RolldownMagicString | undefined;
    const buildNullMap = await rolldown({
      input: './main.js',
      onwarn(warning) {
        nullMapWarnings.push(warning.code ?? warning.message);
      },
      plugins: [
        virtualPlugin({
          './main.js': 'export const value = parseFloat("1.5");\n',
        }),
        {
          name: 'explicit-null-map',
          renderChunk(_code, _chunk, _options, meta) {
            const ms = meta.magicString!;
            ms.prepend('/* null-map */\n');
            consumedNullMap = ms;
            return { code: ms, map: null };
          },
        },
      ],
    });
    onTestFinished(() => buildNullMap.close());
    const nullMapOut = await buildNullMap.generate({ sourcemap: true });
    expect(nullMapWarnings).not.toContain('SOURCEMAP_BROKEN');
    expect(() => consumedNullMap!.toString()).toThrow(CONSUMED_RE);
    const nullChunk = getOutputChunk(nullMapOut)[0];
    expect(nullChunk.code).toContain('/* null-map */\n');

    const buildStringNullMap = await rolldown({
      input: './main.js',
      plugins: [
        virtualPlugin({
          './main.js': 'export const value = parseFloat("1.5");\n',
        }),
        {
          name: 'string-null-map',
          renderChunk(code) {
            return { code: `/* null-map */\n${code}`, map: null };
          },
        },
      ],
    });
    onTestFinished(() => buildStringNullMap.close());
    const stringNullChunk = getOutputChunk(
      await buildStringNullMap.generate({ sourcemap: true }),
    )[0];
    expect(nullChunk.code).toBe(stringNullChunk.code);
    expect(nullChunk.map?.toString()).toBe(stringNullChunk.map?.toString());
    expect(nullChunk.map?.mappings).toBe('');

    // Also works when sourcemap is disabled and hook is async.
    const buildNoSm = await rolldown({
      input: './main.js',
      plugins: [
        virtualPlugin({ './main.js': 'export const x = 1;\n' }),
        {
          name: 'no-sm',
          async renderChunk(_code, _chunk, _options, meta) {
            await Promise.resolve();
            const ms = meta.magicString!;
            ms.prepend('/* nosm */\n');
            return { code: ms };
          },
        },
      ],
    });
    onTestFinished(() => buildNoSm.close());
    const noSmOut = await buildNoSm.generate({ sourcemap: false });
    expect(getOutputChunk(noSmOut)[0].code).toContain('/* nosm */');
    expect(getOutputChunk(noSmOut)[0].map).toBeNull();
  });

  test('direct MagicString sourcemap matches generateMap() across hires modes', async () => {
    const source = 'export const alpha = parseFloat("1.5");\nexport const beta = isNaN(alpha);\n';
    const hiresModes = [undefined, false, true, 'boundary'] as const;

    for (const hires of hiresModes) {
      const edit = (code: string) => {
        const ms = new RolldownMagicString(code, hires === undefined ? undefined : { hires });
        ms.prepend('/* banner */\n');
        const idx = code.indexOf('parseFloat');
        ms.appendLeft(idx, '/* mid */');
        ms.append('\n// footer\n');
        return ms;
      };

      const directBuild = await rolldown({
        input: './main.js',
        plugins: [
          virtualPlugin({ './main.js': source }),
          {
            name: 'direct-ms',
            renderChunk(code) {
              return { code: edit(code) };
            },
          },
        ],
      });
      onTestFinished(() => directBuild.close());

      const explicitBuild = await rolldown({
        input: './main.js',
        plugins: [
          virtualPlugin({ './main.js': source }),
          {
            name: 'explicit-map',
            renderChunk(code) {
              const ms = edit(code);
              return {
                code: ms.toString(),
                map: ms.generateMap({ hires: ms.hires ?? 'boundary' }),
              };
            },
          },
        ],
      });
      onTestFinished(() => explicitBuild.close());

      const directChunk = getOutputChunk(await directBuild.generate({ sourcemap: true }))[0];
      const explicitChunk = getOutputChunk(await explicitBuild.generate({ sourcemap: true }))[0];
      expect(directChunk.code).toBe(explicitChunk.code);
      expect(directChunk.map?.toString()).toBe(explicitChunk.map?.toString());
    }
  });

  test('does not consume meta.magicString when hook returns null or plain string', async () => {
    let stashedNull: RolldownMagicString | undefined;
    let stashedStr: RolldownMagicString | undefined;

    const build = await rolldown({
      input: './main.js',
      plugins: [
        virtualPlugin({ './main.js': 'export const x = 1;\n' }),
        {
          name: 'read-and-return-null',
          renderChunk(_code, _chunk, _options, meta) {
            stashedNull = meta.magicString!;
            stashedNull.prepend('/* unused */');
            return null;
          },
        },
        {
          name: 'read-and-return-string',
          renderChunk(_code, _chunk, _options, meta) {
            stashedStr = meta.magicString!;
            stashedStr.prepend('/* str */\n');
            return { code: stashedStr.toString(), map: stashedStr.generateMap() };
          },
        },
      ],
    });
    onTestFinished(() => build.close());

    await build.generate({ sourcemap: true });
    expect(stashedNull!.toString()).toContain('/* unused */');
    expect(stashedStr!.toString()).toContain('/* str */');
  });

  test('rejects returning the same RolldownMagicString twice in renderChunk or renderBundle', async () => {
    const shared = new RolldownMagicString('export const shared = 1;\n');
    const buildRc = await rolldown({
      input: { a: './a.js', b: './b.js' },
      plugins: [
        virtualPlugin({
          './a.js': 'export const a = 1;\n',
          './b.js': 'export const b = 2;\n',
        }),
        {
          name: 'duplicate-rc',
          renderChunk() {
            return shared;
          },
        },
      ],
    });
    onTestFinished(() => buildRc.close());
    await expect(buildRc.generate()).rejects.toThrow(CONSUMED_RE);

    const buildRb = await rolldown({
      input: { a: './a.js', b: './b.js' },
      plugins: [
        virtualPlugin({
          './a.js': 'export const a = 1;\n',
          './b.js': 'export const b = 2;\n',
        }),
        {
          name: 'duplicate-rb',
          renderBundle(_options, bundle) {
            const ms = new RolldownMagicString('console.log("dup");\n');
            return new Map(Object.keys(bundle).map((fileName) => [fileName, { code: ms }]));
          },
        },
      ],
    });
    onTestFinished(() => buildRb.close());
    await expect(buildRb.generate()).rejects.toThrow(CONSUMED_RE);
  });

  test('rejects non-string and non-BindingMagicString code values with a clear error', async () => {
    const invalidCodes: unknown[] = [
      123,
      null,
      {},
      { isRolldownMagicString: true, toString: () => 'fake' },
    ];

    for (const badCode of invalidCodes) {
      const build = await rolldown({
        input: './main.js',
        plugins: [
          virtualPlugin({ './main.js': 'export const x = 1;\n' }),
          {
            name: 'invalid-code',
            renderChunk() {
              return { code: badCode as string };
            },
          },
        ],
      });
      onTestFinished(() => build.close());
      await expect(build.generate()).rejects.toThrow(INVALID_CODE_RE);
    }
  });

  test('renderBundle consumes returned RolldownMagicString and supports map: null', async () => {
    let stashed: RolldownMagicString | undefined;
    let stashedNull: RolldownMagicString | undefined;

    const build = await rolldown({
      input: { a: './a.js', b: './b.js' },
      plugins: [
        virtualPlugin({
          './a.js': 'export const a = parseFloat("1");\n',
          './b.js': 'export const b = isNaN(1);\n',
        }),
        {
          name: 'rb-magic-string',
          renderBundle(_options, bundle) {
            const msA = new RolldownMagicString(bundle['a.js'].code).prepend('/* rb-a */\n');
            const msB = new RolldownMagicString(bundle['b.js'].code).prepend('/* rb-b */ ');
            stashed = msA;
            stashedNull = msB;
            return new Map([
              ['a.js', { code: msA }],
              ['b.js', { code: msB, map: null }],
            ]);
          },
        },
      ],
    });
    onTestFinished(() => build.close());

    const output = await build.generate({ sourcemap: true });
    const chunks = new Map(getOutputChunk(output).map((c) => [c.fileName, c]));
    expect(chunks.get('a.js')!.code).toContain('/* rb-a */');
    expect(chunks.get('b.js')!.code).toContain('/* rb-b */ ');

    expect(() => stashed!.toString()).toThrow(CONSUMED_RE);
    expect(() => stashedNull!.toString()).toThrow(CONSUMED_RE);

    const mapA = new TraceMap(JSON.parse(JSON.stringify(chunks.get('a.js')!.map)));
    const origA = originalPositionFor(mapA, locate(chunks.get('a.js')!.code, 'parseFloat'));
    expect(origA).toMatchObject({ source: expect.stringMatching(/a\.js$/), line: 1, column: 17 });
  });
});
