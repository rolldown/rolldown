import { rolldown } from 'rolldown';
import { expect, test } from 'vitest';

test('dropLabels applies when the linker folds away a possible TDZ read', async () => {
  const sources: Record<string, string> = {
    flags: 'export const enabled = false;',
    entry: `
      import { enabled } from 'flags';
      export const value = enabled ? later : 7, later = 0;
      export const output = [];
      DEBUG: output.push('unexpected');
      KEEP: output.push(value);
    `,
  };
  const bundle = await rolldown({
    input: 'entry',
    plugins: [{ name: 'virtual', resolveId: (id) => id, load: (id) => sources[id] }],
  });
  try {
    async function run(dropLabels: string[]) {
      const {
        output: [entry],
      } = await bundle.generate({ minify: { compress: { dropLabels, dropDebugger: false } } });
      const mod = await import(`data:text/javascript,${encodeURIComponent(entry.code)}`);
      return mod.output;
    }

    expect(await run(['DEBUG'])).toEqual([7]);
    expect(await run([])).toEqual(['unexpected', 7]);
  } finally {
    await bundle.close();
  }
});
