import path from 'node:path';
import { rolldown, type RolldownLog } from 'rolldown';
import { viteDynamicImportVarsPlugin, viteImportGlobPlugin } from 'rolldown/experimental';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const warnings: RolldownLog[] = [];

export default defineTest({
  config: {
    input: './main.js',
    experimental: {
      importDefer: true,
      importAttributes: true,
    },
    onLog(level, log) {
      if (level === 'warn') {
        warnings.push(log);
      }
    },
    plugins: [
      {
        name: 'custom-query',
        resolveId(source, importer) {
          if (source.endsWith('?custom=1') && importer) {
            const base = source.slice(0, -'?custom=1'.length);
            return `${path.resolve(path.dirname(importer), base)}?custom=1`;
          }
        },
        load(id) {
          if (id.endsWith('?custom=1')) {
            const baseName = path.basename(id.slice(0, -'?custom=1'.length), '.js');
            return `import { log } from '../log.js'; log.push('${baseName}-query'); export const name = '${baseName.toUpperCase()}-query';`;
          }
        },
      },
      viteDynamicImportVarsPlugin({
        async resolver(id) {
          return id.replace('@', path.resolve(import.meta.dirname, 'pages'));
        },
      }),
      viteImportGlobPlugin(),
    ],
  },
  async afterTest(output) {
    // Only the `@vite-ignore` call should warn; all rewritten `import.defer()` globs keep deferral.
    expect(warnings).toHaveLength(1);
    expect(warnings[0]?.code).toBe('UNSUPPORTED_FEATURE');
    expect(warnings[0]?.message).toContain('@vite-ignore');

    const mainChunk = output.output.find((item) => item.type === 'chunk' && item.name === 'main');
    expect(mainChunk?.type).toBe('chunk');
    if (mainChunk?.type === 'chunk') {
      expect(mainChunk.code).toContain('import.source(`./wasm/${name}.wasm`)');
    }

    await import('./assert.mjs');

    // Control check: standalone `viteDynamicImportVarsPlugin` emits `phase: "defer"` only for `import.defer()`.
    const standaloneBundle = await rolldown({
      input: path.resolve(import.meta.dirname, 'main.js'),
      plugins: [
        viteDynamicImportVarsPlugin({
          async resolver(id) {
            return id.replace('@', path.resolve(import.meta.dirname, 'pages'));
          },
        }),
      ],
      onLog() {},
    });
    const standaloneOut = await standaloneBundle.generate({ format: 'esm' });
    await standaloneBundle.close();
    const standaloneCode = standaloneOut.output[0].code;
    expect(standaloneCode).toContain('import.meta.glob("./pages/*.js", { phase: "defer" })');
    expect(standaloneCode).toMatch(
      /import\.meta\.glob\("\.\/pages\/\*\.js",\s*\{\s*query:\s*"\?custom=1",\s*phase:\s*"defer"\s*\}\)/,
    );
    expect(standaloneCode).toMatch(
      /import\.meta\.glob\("\.\/pages\/\*\.json",\s*\{\s*with:\s*\{\s*type:\s*"json"\s*\},\s*phase:\s*"defer"\s*\}\)/,
    );

    // Control check: when `experimental.importDefer` is off, variable `import.defer()` still bundles
    // matching files via glob expansion and lowers them to eager `import()` with warnings.
    const optionOffWarnings: RolldownLog[] = [];
    const optionOffBundle = await rolldown({
      input: path.resolve(import.meta.dirname, 'main.js'),
      plugins: [
        {
          name: 'custom-query',
          resolveId(source, importer) {
            if (source.endsWith('?custom=1') && importer) {
              const base = source.slice(0, -'?custom=1'.length);
              return `${path.resolve(path.dirname(importer), base)}?custom=1`;
            }
          },
          load(id) {
            if (id.endsWith('?custom=1')) {
              return `export const name = 'query';`;
            }
          },
        },
        viteDynamicImportVarsPlugin({
          async resolver(id) {
            return id.replace('@', path.resolve(import.meta.dirname, 'pages'));
          },
        }),
        viteImportGlobPlugin(),
      ],
      onLog(level, log) {
        if (level === 'warn') optionOffWarnings.push(log);
      },
    });
    const optionOffOut = await optionOffBundle.generate({ format: 'esm' });
    await optionOffBundle.close();
    expect(optionOffWarnings.length).toBeGreaterThan(0);
    expect(optionOffWarnings.every((w) => w.code === 'UNSUPPORTED_FEATURE')).toBe(true);
    const chunkNames = optionOffOut.output
      .filter((item) => item.type === 'chunk')
      .map((item) => item.name);
    expect(chunkNames).toContain('a');
    expect(chunkNames).toContain('b');
  },
});
