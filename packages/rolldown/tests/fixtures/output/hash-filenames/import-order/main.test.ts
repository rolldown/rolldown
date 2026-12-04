import { posix } from 'node:path';
import { rolldown, type OutputChunk, type OutputOptions } from 'rolldown';
import { getOutputChunk } from 'rolldown-tests/utils';
import { expect, test } from 'vitest';

type Modules = Record<string, string>;

async function build(modules: Modules, input = ['main.js'], output: OutputOptions = {}) {
  const bundle = await rolldown({
    input,
    plugins: [
      {
        name: 'virtual',
        resolveId(id, importer) {
          const file =
            importer && id.startsWith('.') ? posix.join(posix.dirname(importer), id) : id;
          if (Object.hasOwn(modules, file)) return file;
        },
        load(id) {
          return modules[id];
        },
      },
    ],
  });
  try {
    return getOutputChunk(await bundle.generate({ entryFileNames: '[name]-[hash].js', ...output }));
  } finally {
    await bundle.close();
  }
}

function chunkByName(chunks: OutputChunk[], name: string) {
  const chunk = chunks.find((chunk) => chunk.name === name);
  expect(chunk).toBeDefined();
  return chunk!;
}

function expectDifferentEntry(before: OutputChunk[], after: OutputChunk[]) {
  const first = chunkByName(before, 'main');
  const second = chunkByName(after, 'main');
  expect(second.code).not.toBe(first.code);
  expect(second.fileName).not.toBe(first.fileName);
}

test.each([
  { a: '[hash].js', b: '[hash].js' },
  { a: 'leaf/./[hash].js', b: 'leaf/[hash].js' },
  { a: 'tmp/../leaf-[hash].js', b: 'leaf-[hash].js' },
  { a: 'leaf//[hash].js', b: 'leaf/[hash].js' },
])('rehashes when a child swaps imports (filename templates $a and $b)', async ({ a, b }) => {
  function buildWithOrder(dependencies: string[]) {
    return build(
      {
        'main.js': 'import "./b.js"; import "./child.js"; console.log("main");',
        'child.js':
          dependencies.map((name) => `import "./${name}.js";`).join('\n') +
          '\nconsole.log("child");',
        'a.js': 'console.log("a");',
        'b.js': 'console.log("b");',
        'only-a.js': 'import "./a.js"; console.log("only-a");',
        'only-b.js': 'import "./b.js"; console.log("only-b");',
        'only-child.js': 'import "./child.js"; console.log("only-child");',
      },
      ['main.js', 'only-a.js', 'only-b.js', 'only-child.js'],
      {
        chunkFileNames: ({ name }) => {
          if (name === 'a') return a;
          if (name === 'b') return b;
          return '[hash].js';
        },
      },
    );
  }

  expectDifferentEntry(await buildWithOrder(['a', 'b']), await buildWithOrder(['b', 'a']));
});

const pages = {
  'a/page.js': 'console.log("page a");',
  'b/page.js': 'console.log("page b");',
};
const importPages = 'import("./a/page.js"); import("./b/page.js");';

function navigation(target: 'a' | 'b'): Modules {
  return {
    ...pages,
    'main.js': `${importPages} import("./nav.js").then((m) => m.go());`,
    'nav.js': `export const go = () => import("./${target}/page.js");`,
  };
}

test('changes an importer hash when a dynamic import switches targets with default chunk names', async () => {
  expectDifferentEntry(await build(navigation('a')), await build(navigation('b')));
});

test('uses the same repeated-reference hash on native and WASI', async () => {
  const entry = chunkByName(await build(navigation('a')), 'main');
  expect(entry.fileName).toBe('main-w6XFYRkc.js');
});

test('changes an importer hash when a dynamic import switches targets inside a cycle', async () => {
  function withCycle(target: 'a' | 'b') {
    const modules = navigation(target);
    modules['nav.js'] += ' import("./main.js");';
    return modules;
  }

  expectDifferentEntry(await build(withCycle('a')), await build(withCycle('b')));
});

test('changes an importer hash when a child reorders dynamic imports', async () => {
  function withOrder(first: 'a' | 'b', second: 'a' | 'b') {
    return {
      ...navigation('a'),
      'nav.js': `export const go = () => Promise.all([import("./${first}/page.js"), import("./${second}/page.js")]);`,
    };
  }

  expectDifferentEntry(await build(withOrder('a', 'b')), await build(withOrder('b', 'a')));
});

test('changes an importer hash when two children swap dynamic import targets', async () => {
  function withTargets(nav: 'a' | 'b', menu: 'a' | 'b') {
    return {
      ...navigation(nav),
      'main.js': `${importPages} import("./nav.js").then((m) => m.go()); import("./menu.js").then((m) => m.go());`,
      'menu.js': `export const go = () => import("./${menu}/page.js");`,
    };
  }

  expectDifferentEntry(await build(withTargets('a', 'b')), await build(withTargets('b', 'a')));
});

test('changes an entry hash when its third dynamic import repeats a different target', async () => {
  function withThirdImport(target: 'a' | 'b') {
    return {
      ...pages,
      'main.js': `${importPages} import("./${target}/page.js");`,
    };
  }

  expectDifferentEntry(await build(withThirdImport('a')), await build(withThirdImport('b')));
});

test('keeps the other entry and shared chunk names when only one entry changes', async () => {
  const modules = {
    'main.js': 'import("./shared.js"); console.log("main");',
    'other.js': 'import("./shared.js"); console.log("other");',
    'shared.js': 'console.log("shared");',
  };
  const input = ['main.js', 'other.js'];
  const before = await build(modules, input);
  const after = await build(
    { ...modules, 'main.js': modules['main.js'] + ' console.log("changed");' },
    input,
  );

  expectDifferentEntry(before, after);
  for (const name of ['other', 'shared']) {
    expect(chunkByName(after, name).fileName).toBe(chunkByName(before, name).fileName);
  }
});
