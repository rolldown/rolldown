import { rolldown } from 'rolldown';
import type { Plugin, RolldownPluginOption } from 'rolldown';
import { describe, expect, test } from 'vitest';

// A chunk whose unminified render provably fails a `renderChunk` filter is minified before its
// hooks and skips them. The hook must still run on exactly the chunks a build without
// minification runs it on.

const files: Record<string, string> = {
  a: `import { shared } from 'virtual:shared';\nconsole.log(shared, 'MARK_A');`,
  b: `import { shared } from 'virtual:shared';\nconsole.log(shared);`,
  shared: `export const shared = String(Math.random());`,
};

const virtual: Plugin = {
  name: 'virtual',
  resolveId(id) {
    if (id.startsWith('virtual:')) return '\0' + id;
  },
  load(id) {
    if (id.startsWith('\0virtual:')) return files[id.slice('\0virtual:'.length)];
  },
};

type Filter = NonNullable<Extract<Plugin['renderChunk'], { filter?: unknown }>['filter']>;

async function run(filter: Filter, minify: boolean) {
  const ran: string[] = [];
  const plugins: RolldownPluginOption = [
    virtual,
    {
      name: 'filtered',
      renderChunk: {
        filter,
        handler(_code, chunk) {
          ran.push(chunk.name);
          return null;
        },
      },
    },
  ];
  const bundle = await rolldown({ input: { a: 'virtual:a', b: 'virtual:b' }, plugins });
  await bundle.generate({ format: 'esm', minify });
  await bundle.close();
  return ran.sort();
}

describe('renderChunk filter routing', () => {
  test.each([
    ['string', { code: 'MARK_A' }],
    ['regex', { code: /MARK_A/ }],
    ['global regex', { code: /MARK_[A-Z]/g }],
    ['include list', { code: { include: [/NEVER_MARK/g, 'MARK_A'] } }],
  ] satisfies [string, Filter][])(
    '%s filter runs on the matching chunk only',
    async (_, filter) => {
      expect(await run(filter, false)).toEqual(['a']);
      // Twice: a `g` regex must not carry `lastIndex` between chunks or builds.
      expect(await run(filter, true)).toEqual(['a']);
      expect(await run(filter, true)).toEqual(['a']);
    },
  );

  test('a filter that matches no chunk', async () => {
    expect(await run({ code: /NEVER_MARK/g }, false)).toEqual([]);
    expect(await run({ code: /NEVER_MARK/g }, true)).toEqual([]);
  });

  test('an exclude-only filter runs on every chunk', async () => {
    const unminified = await run({ code: { exclude: 'NEVER_MARK' } }, false);
    expect(unminified.length).toBeGreaterThan(1);
    expect(await run({ code: { exclude: 'NEVER_MARK' } }, true)).toEqual(unminified);
  });
});
