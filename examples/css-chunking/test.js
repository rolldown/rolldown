import assert from 'node:assert/strict';
import { test } from 'node:test';
import { rolldown } from 'rolldown';
import { cssChunkingPlugin } from './css-chunking-plugin.js';

async function buildRoutes(a, b) {
  const routes = {
    'main.js':
      "export const loadA = () => import('a.js'); export const loadB = () => import('b.js');",
    'a.js': a + 'export default "a";',
    'b.js': b + 'export default "b";',
    'shared.js': "import 'base.css'; import 'text.css';",
  };
  const build = await rolldown({
    input: 'main.js',
    plugins: [
      {
        name: 'virtual-routes',
        resolveId: (id) => id,
        load(id) {
          return id.endsWith('.css') ? '.' + id.slice(0, -4) + ' {}' : routes[id];
        },
      },
      cssChunkingPlugin(),
    ],
  });
  try {
    const { output } = await build.generate({
      format: 'es',
      chunkFileNames: 'js/[name].js',
      assetFileNames: 'css/[name][extname]',
    });
    const files = Object.fromEntries(output.map((file) => [file.fileName, file]));
    assert.doesNotMatch(files['main.js'].code, /\.css/);
    function styles(route) {
      const chunk = files['js/' + route + '.js'];
      return Array.from(
        chunk.code.matchAll(/\.\.\/(css\/\w+\.css)/g),
        ([, file]) => files[file].source,
      );
    }
    return {
      a: styles('a'),
      b: styles('b'),
      count: output.filter((f) => f.type === 'asset').length,
    };
  } finally {
    await build.close();
  }
}

test('merge a common prefix but keep the shared suffix after the page styles', async () => {
  const result = await buildRoutes(
    "import 'shared.js'; import 'base.css'; import 'sale.css'; import 'disabled.css';",
    "import 'shared.js'; import 'signup.css'; import 'disabled.css';",
  );
  assert.deepEqual(result, {
    a: ['.base {}\n.text {}', '.sale {}', '.disabled {}'],
    b: ['.base {}\n.text {}', '.signup {}', '.disabled {}'],
    count: 4,
  });
});

test('reference the same two assets in opposite orders', async () => {
  const result = await buildRoutes(
    "import 'x.css'; import 'y.css';",
    "import 'y.css'; import 'x.css';",
  );
  assert.deepEqual(result, { a: ['.x {}', '.y {}'], b: ['.y {}', '.x {}'], count: 2 });
});

test('do not pull a private style into a route that needs only its neighbor', async () => {
  const result = await buildRoutes("import 'x.css'; import 'y.css';", "import 'y.css';");
  assert.deepEqual(result, { a: ['.x {}', '.y {}'], b: ['.y {}'], count: 2 });
});
