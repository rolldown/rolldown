import type { OutputChunk, Plugin } from 'rolldown';
import { rolldown } from 'rolldown';
import { expect, test } from 'vitest';

const source = 'export function add(first, second) { return first + second; }';

async function generate(debug: boolean) {
  const plugin: Plugin = {
    name: 'virtual',
    resolveId(id) {
      if (id === 'entry') return id;
    },
    load(id) {
      if (id === 'entry') return source;
    },
  };
  const bundle = await rolldown({ input: 'entry', plugins: [plugin] });
  try {
    const output = await bundle.generate({
      minify: { compress: false, mangle: { debug } },
    });
    return output.output.find((item): item is OutputChunk => item.type === 'chunk')!.code;
  } finally {
    await bundle.close();
  }
}

test('output minification propagates mangle.debug', async () => {
  expect(await generate(true)).toContain('slot_0');
  expect(await generate(false)).not.toContain('slot_');
});
