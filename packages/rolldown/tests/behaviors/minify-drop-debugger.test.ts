import type { OutputOptions } from 'rolldown';
import { rolldown } from 'rolldown';
import { expect, test } from 'vitest';

test('dropDebugger applies to the rendered chunk when preserving possible TDZ reads', async () => {
  const bundle = await rolldown({
    input: 'entry',
    plugins: [
      {
        name: 'virtual',
        resolveId: (id) => id,
        load: () => 'export const [value = later] = [1], later = 42; debugger;',
        renderChunk: (code) => `${code}\nif (globalThis.debug) debugger;`,
      },
    ],
  });
  try {
    async function generate(minify: OutputOptions['minify']) {
      const {
        output: [entry],
      } = await bundle.generate({ banner: 'debugger;', minify });
      return entry.code;
    }

    expect(await generate(true)).not.toContain('debugger');
    expect(await generate({ compress: { dropDebugger: true } })).not.toContain('debugger');
    const kept = await generate({ compress: { dropDebugger: false, dropConsole: true } });
    expect(kept.match(/\bdebugger\b/g)).toHaveLength(3);
  } finally {
    await bundle.close();
  }
});
