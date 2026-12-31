import { originalPositionFor, TraceMap } from '@jridgewell/trace-mapping';
import { build, type OutputChunk, type Plugin, rolldown, RolldownMagicString } from 'rolldown';
import { describe, expect, onTestFinished, test } from 'vitest';
import { virtualPlugin } from '../src/inline-common-chunks/harness';
import { getLocation, getOutputChunk } from '../src/utils';

const CONSUMED_RE = /already returned from a `renderChunk` or `renderBundle` hook/;
const INVALID_CODE_RE = /Expected a string or a `RolldownMagicString`/;
const MAIN_SRC = 'export const value = parseFloat("1.5");\n';

async function runBuild(
  plugins: Plugin[],
  {
    files = { './main.js': MAIN_SRC } as Record<string, string>,
    input = './main.js' as string | Record<string, string>,
    sourcemap = true,
  } = {},
) {
  const warnings: string[] = [];
  const output = await build({
    input,
    write: false,
    onwarn(w) {
      warnings.push(w.code ?? w.message);
    },
    plugins: [virtualPlugin(files), ...plugins],
    output: { sourcemap },
  });
  return { chunks: getOutputChunk(output), warnings };
}

function originalPos(chunk: OutputChunk, token: string) {
  expect(chunk.code).toContain(token);
  return originalPositionFor(new TraceMap(chunk.map!.toString()), getLocation(chunk.code, token));
}

describe('renderChunk and renderBundle RolldownMagicString lifecycle', () => {
  test('returning meta.magicString directly or as { code } consumes it immediately', async () => {
    let firstMs: RolldownMagicString | undefined;
    let secondMs: RolldownMagicString | undefined;

    const { chunks, warnings } = await runBuild([
      {
        name: 'direct-return',
        renderChunk(_code, _chunk, _options, meta) {
          firstMs = meta.magicString!.prepend('/* first */\n');
          return firstMs;
        },
      },
      {
        name: 'object-return',
        renderChunk(_code, _chunk, _options, meta) {
          // Hook 1's instance is already consumed before hook 2 runs.
          expect(() => firstMs!.toString()).toThrow(CONSUMED_RE);
          secondMs = meta.magicString!.prepend('/* second */\n');
          return { code: secondMs };
        },
      },
    ]);

    expect(warnings).not.toContain('SOURCEMAP_BROKEN');
    const chunk = chunks[0];
    expect(chunk.code).toContain('/* first */');
    expect(chunk.code).toContain('/* second */');
    expect(originalPos(chunk, 'parseFloat')).toMatchObject({
      source: expect.stringMatching(/main\.js$/),
      line: 1,
      column: 21,
    });

    for (const ms of [firstMs!, secondMs!]) {
      expect(() => ms.toString()).toThrow(CONSUMED_RE);
      expect(() => ms.length()).toThrow(CONSUMED_RE);
      expect(() => ms.hasChanged()).toThrow(CONSUMED_RE);
      expect(() => ms.original).toThrow(CONSUMED_RE);
      expect(() => ms.generateMap({})).toThrow(CONSUMED_RE);
      expect(() => ms.append('x')).toThrow(CONSUMED_RE);
      expect(() => ms.overwrite(0, 1, 'x')).toThrow(CONSUMED_RE);
    }
  });

  test('supports clone()/snip(), explicit map overriding hires, lazy getters, map: null, and sourcemap: false', async () => {
    let keptClone: RolldownMagicString | undefined;
    let sentClone: RolldownMagicString | undefined;
    let keptSnip: RolldownMagicString | undefined;
    let sentSnip: RolldownMagicString | undefined;
    let consumedExplicit: RolldownMagicString | undefined;
    let consumedLazy: RolldownMagicString | undefined;

    const { chunks, warnings } = await runBuild([
      {
        name: 'clone-and-snip',
        renderChunk(code) {
          keptClone = new RolldownMagicString(code).prepend('/* cloned */\n');
          sentClone = keptClone.clone();
          return { code: sentClone };
        },
      },
      {
        name: 'snip',
        renderChunk(code) {
          keptSnip = new RolldownMagicString(code);
          sentSnip = keptSnip.snip(0, code.length);
          return { code: sentSnip };
        },
      },
      {
        name: 'explicit-map-overrides-hires-false',
        renderChunk(code) {
          // `hires: false` alone omits intra-line columns; explicit boundary map preserves `parseFloat`.
          consumedExplicit = new RolldownMagicString(code, { hires: false }).prepend(
            '/* explicit */ ',
          );
          return {
            code: consumedExplicit,
            map: consumedExplicit.generateMap({ hires: 'boundary' }),
          };
        },
      },
      {
        name: 'lazy-code-initializes-map',
        renderChunk(_code, _chunk, _options, meta) {
          let lazyMap: ReturnType<RolldownMagicString['generateMap']> | undefined;
          let mapReads = 0;
          return {
            get code() {
              consumedLazy = meta.magicString!.prepend('/* lazy */ ');
              lazyMap = consumedLazy.generateMap({ hires: 'boundary' });
              return consumedLazy;
            },
            get map() {
              mapReads++;
              expect(mapReads).toBe(1);
              return lazyMap;
            },
          };
        },
      },
    ]);

    expect(warnings).not.toContain('SOURCEMAP_BROKEN');
    expect(chunks[0].code).toContain('/* cloned */\n');
    expect(chunks[0].code).toContain('/* explicit */ ');
    expect(chunks[0].code).toContain('/* lazy */ ');
    expect(keptClone!.toString()).toContain('/* cloned */\n');
    expect(keptSnip!.toString()).toContain('parseFloat');
    for (const ms of [sentClone!, sentSnip!, consumedExplicit!, consumedLazy!]) {
      expect(() => ms.toString()).toThrow(CONSUMED_RE);
    }
    expect(originalPos(chunks[0], 'parseFloat')).toMatchObject({
      source: expect.stringMatching(/main\.js$/),
      line: 1,
      column: 21,
    });

    // Explicit `map: null` matches `{ code: string, map: null }` and still consumes `ms`.
    let consumedNull: RolldownMagicString | undefined;
    const nullRes = await runBuild([
      {
        name: 'null-map',
        renderChunk(_code, _chunk, _options, meta) {
          consumedNull = meta.magicString!.prepend('/* null-map */\n');
          return { code: consumedNull, map: null };
        },
      },
    ]);
    const stringNullRes = await runBuild([
      {
        name: 'string-null-map',
        renderChunk: (code) => ({ code: `/* null-map */\n${code}`, map: null }),
      },
    ]);
    expect(nullRes.warnings).not.toContain('SOURCEMAP_BROKEN');
    expect(() => consumedNull!.toString()).toThrow(CONSUMED_RE);
    expect(nullRes.chunks[0].code).toBe(stringNullRes.chunks[0].code);
    expect(nullRes.chunks[0].map?.toString()).toBe(stringNullRes.chunks[0].map?.toString());
    expect(nullRes.chunks[0].map?.mappings).toBe('');

    // Async hook with `sourcemap: false` still consumes `ms`.
    let consumedNoSm: RolldownMagicString | undefined;
    const noSmRes = await runBuild(
      [
        {
          name: 'async-no-sm',
          async renderChunk(_code, _chunk, _options, meta) {
            await Promise.resolve();
            consumedNoSm = meta.magicString!.prepend('/* nosm */\n');
            return { code: consumedNoSm };
          },
        },
      ],
      { sourcemap: false },
    );
    expect(() => consumedNoSm!.toString()).toThrow(CONSUMED_RE);
    expect(noSmRes.chunks[0].code).toContain('/* nosm */');
    expect(noSmRes.chunks[0].map).toBeNull();
  });

  test('direct MagicString sourcemap matches generateMap() across hires modes', async () => {
    const source = 'export const alpha = parseFloat("1.5");\nexport const beta = isNaN(alpha);\n';
    const modes = {
      unset: undefined,
      false: false,
      true: true,
      boundary: 'boundary',
    } as const;
    const files = Object.fromEntries(Object.keys(modes).map((k) => [`./${k}.js`, source]));
    const input = Object.fromEntries(Object.keys(modes).map((k) => [k, `./${k}.js`]));
    const edit = (code: string, name: string) => {
      const hires = modes[name as keyof typeof modes];
      const ms = new RolldownMagicString(code, hires === undefined ? undefined : { hires });
      ms.prepend('/* banner */\n');
      ms.appendLeft(code.indexOf('parseFloat'), '/* mid */');
      ms.append('\n// footer\n');
      return ms;
    };

    const [direct, explicit] = await Promise.all([
      runBuild(
        [{ name: 'direct', renderChunk: (code, chunk) => ({ code: edit(code, chunk.name) }) }],
        {
          files,
          input,
        },
      ),
      runBuild(
        [
          {
            name: 'explicit',
            renderChunk(code, chunk) {
              const ms = edit(code, chunk.name);
              return {
                code: ms.toString(),
                map: ms.generateMap({ hires: ms.hires ?? 'boundary' }),
              };
            },
          },
        ],
        { files, input },
      ),
    ]);

    const explicitByName = new Map(explicit.chunks.map((c) => [c.name, c]));
    for (const chunk of direct.chunks) {
      const ref = explicitByName.get(chunk.name)!;
      expect(chunk.code).toBe(ref.code);
      expect(chunk.map?.toString()).toBe(ref.map?.toString());
    }
  });

  test('does not consume meta.magicString when hook returns null or plain string', async () => {
    let stashedNull: RolldownMagicString | undefined;
    let stashedStr: RolldownMagicString | undefined;

    await runBuild([
      {
        name: 'return-null',
        renderChunk(_code, _chunk, _options, meta) {
          stashedNull = meta.magicString!.prepend('/* unused */');
          return null;
        },
      },
      {
        name: 'return-string',
        renderChunk(_code, _chunk, _options, meta) {
          stashedStr = meta.magicString!.prepend('/* str */\n');
          return { code: stashedStr.toString(), map: stashedStr.generateMap() };
        },
      },
    ]);

    expect(stashedNull!.toString()).toContain('/* unused */');
    expect(stashedStr!.toString()).toContain('/* str */');
  });

  test('rejects returning the same RolldownMagicString twice in renderChunk or renderBundle', async () => {
    const files = { './a.js': 'export const a = 1;\n', './b.js': 'export const b = 2;\n' };
    const input = { a: './a.js', b: './b.js' };
    const shared = new RolldownMagicString('export const shared = 1;\n');

    await expect(
      runBuild([{ name: 'dup-rc', renderChunk: () => shared }], { files, input }),
    ).rejects.toThrow(CONSUMED_RE);

    await expect(
      runBuild(
        [
          {
            name: 'dup-rb',
            renderBundle(_options, bundle) {
              const ms = new RolldownMagicString('console.log("dup");\n');
              return new Map(Object.keys(bundle).map((fileName) => [fileName, { code: ms }]));
            },
          },
        ],
        { files, input },
      ),
    ).rejects.toThrow(CONSUMED_RE);
  });

  test('rejects invalid code values including prototype-spoofed objects', async () => {
    const spoofedNative = Object.setPrototypeOf(
      new RolldownMagicString('export const x = 1;').generateMap(),
      RolldownMagicString.prototype,
    );
    const invalidCodes: unknown[] = [
      123,
      null,
      {},
      Object.create(RolldownMagicString.prototype),
      spoofedNative,
    ];
    let current: unknown;

    const b = await rolldown({
      input: './main.js',
      plugins: [
        virtualPlugin({ './main.js': 'export const x = 1;\n' }),
        { name: 'invalid-code', renderChunk: () => ({ code: current as string }) },
      ],
    });
    onTestFinished(() => b.close());

    for (const bad of invalidCodes) {
      current = bad;
      await expect(b.generate()).rejects.toThrow(INVALID_CODE_RE);
    }
  });

  test('renderBundle consumes returned RolldownMagicString and supports map: null', async () => {
    let stashedA: RolldownMagicString | undefined;
    let stashedB: RolldownMagicString | undefined;
    const files = {
      './a.js': 'export const a = parseFloat("1");\n',
      './b.js': 'export const b = isNaN(1);\n',
    };
    const input = { a: './a.js', b: './b.js' };

    const [{ chunks, warnings }, { chunks: controlChunks }] = await Promise.all([
      runBuild(
        [
          {
            name: 'rb-magic-string',
            renderBundle(_options, bundle) {
              stashedA = new RolldownMagicString(bundle['a.js'].code).prepend('/* rb-a */\n');
              stashedB = new RolldownMagicString(bundle['b.js'].code).prepend('/* rb-b */ ');
              return new Map([
                ['a.js', { code: stashedA }],
                ['b.js', { code: stashedB, map: null }],
              ]);
            },
          },
        ],
        { files, input },
      ),
      runBuild(
        [
          {
            name: 'rb-string-null-control',
            renderBundle: (_options, bundle) =>
              new Map([['b.js', { code: `/* rb-b */ ${bundle['b.js'].code}`, map: null }]]),
          },
        ],
        { files, input },
      ),
    ]);

    const byName = new Map(chunks.map((c) => [c.fileName, c]));
    const controlB = controlChunks.find((c) => c.fileName === 'b.js')!;
    expect(warnings).not.toContain('SOURCEMAP_BROKEN');
    expect(byName.get('a.js')!.code).toContain('/* rb-a */');
    expect(byName.get('b.js')!.code).toBe(controlB.code);
    expect(byName.get('b.js')!.map?.toString()).toBe(controlB.map?.toString());
    expect(() => stashedA!.toString()).toThrow(CONSUMED_RE);
    expect(() => stashedB!.toString()).toThrow(CONSUMED_RE);
    expect(originalPos(byName.get('a.js')!, 'parseFloat')).toMatchObject({
      source: expect.stringMatching(/a\.js$/),
      line: 1,
      column: 17,
    });
  });
});
