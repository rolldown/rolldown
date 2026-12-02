import { rolldown } from 'rolldown';
import { expect, test } from 'vitest';

// Large ASCII code reaches JS hooks as V8 external strings that borrow Rust buffers
// (see crates/rolldown_binding/src/options/plugin/types/binding_shared_string.rs).
// Hooks must see the same string as with a copy, also after Rust has dropped the buffer.

// Pads a module past the size threshold with comment lines.
const pad = (code: string, comment: string) => code + `// ${comment}\n`.repeat(4096);
const modules: Record<string, string> = {
  ascii: pad('export const ascii = 1;\n', 'plain ascii'),
  // Non-ASCII code is copied; UTF-8 bytes read as Latin-1 would come out wrong.
  unicode: pad('export const unicode = "café 😀 中文";\n', 'café 😀 中文'),
  large: `export const large = "${'x'.repeat(1024 * 1024)}";\n`,
};

test('hook code stays intact across awaits and after the bundle is closed', async () => {
  const transformed = new Map<string, string>();
  const rendered: Array<[code: string, copy: string]> = [];

  const bundle = await rolldown({
    input: 'entry',
    plugins: [
      {
        name: 'source',
        resolveId: (id) => id,
        load: (id) =>
          modules[id] ??
          Object.keys(modules)
            .map((name) => `export * from '${name}';`)
            .join('\n'),
      },
      {
        name: 'inspect',
        async transform(code, id) {
          await new Promise((resolve) => setTimeout(resolve, 1));
          if (id in modules) transformed.set(id, code);
          return null;
        },
        async renderChunk(code) {
          await new Promise((resolve) => setTimeout(resolve, 1));
          rendered.push([code, Buffer.from(code).toString()]);
          return null;
        },
      },
    ],
  });
  await bundle.generate({ format: 'esm' });
  // With minification, the minifier reads the chunk code while the hook still holds it.
  const minified = await bundle.generate({ format: 'esm', minify: true });
  await bundle.close();

  // Boolean checks, so a failure doesn't print a 1 MB diff.
  expect([...transformed.keys()].sort()).toEqual(Object.keys(modules).sort());
  for (const [id, code] of transformed) expect(code === modules[id], id).toBe(true);
  expect(rendered).toHaveLength(2);
  for (const [code, copy] of rendered) {
    expect(code === copy).toBe(true);
    expect(code).toContain('café 😀 中文');
  }
  expect(minified.output[0].code).toContain('x'.repeat(1024 * 1024));
});
