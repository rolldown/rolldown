import path from 'node:path';
import { rolldown, type RolldownLog } from 'rolldown';
import { viteBuildImportAnalysisPlugin } from 'rolldown/experimental';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const warnings: RolldownLog[] = [];

export default defineTest({
  config: {
    input: './main.js',
    experimental: { importDefer: true },
    onLog(level, log) {
      if (level === 'warn') {
        warnings.push(log);
      }
    },
    plugins: [
      {
        name: 'replace_preload_markers',
        renderChunk(code) {
          return code.replace(/__VITE_PRELOAD__[\da-f]{32}/g, (match) => JSON.stringify([match]));
        },
      },
      viteBuildImportAnalysisPlugin({
        preloadCode: `export const __vitePreload = (v, deps) => {
          (globalThis.__buildImportAnalysisDeferPreloads ??= []).push(deps);
          return v().catch((err) => {
            (globalThis.__buildImportAnalysisDeferPreloadErrors ??= []).push(err);
            throw err;
          });
        };`,
        insertPreload: true,
        renderBuiltUrl: false,
        isRelativeBase: false,
      }),
    ],
  },
  async afterTest(output) {
    // Only the non-static `loadDynamicSpecifier` call should warn; inserting `__vitePreload`
    // before `import defer * as tla` must not trigger `ImportAfterAsyncDeferredImport` fallback.
    expect(warnings).toHaveLength(1);
    expect(warnings[0]?.code).toBe('UNSUPPORTED_FEATURE');
    expect(warnings[0]?.message).toContain('specifier that is not a static string');

    const mainChunk = output.output.find((item) => item.type === 'chunk' && item.name === 'main');
    expect(mainChunk?.type).toBe('chunk');
    if (mainChunk?.type === 'chunk') {
      const preloadMatches = mainChunk.code.match(/__VITE_PRELOAD__[\da-f]{32}/g) ?? [];
      expect(preloadMatches).toHaveLength(9);
      expect(new Set(preloadMatches).size).toBe(9);
    }

    await import('./assert.mjs');

    // Regression check: inserting `__vitePreload` before a leading `import defer` at index 0
    // (or pushing it when no `import defer` is present) must preserve file-level JSX pragmas.
    for (const hasStaticDefer of [false, true]) {
      const jsxWarnings: RolldownLog[] = [];
      const jsxBuild = await rolldown({
        input: 'virtual:jsx-pragma.jsx',
        experimental: { importDefer: true },
        onLog(level, log) {
          if (level === 'warn') jsxWarnings.push(log);
        },
        plugins: [
          {
            name: 'virtual-jsx-pragma',
            resolveId(id) {
              if (id === 'virtual:jsx-pragma.jsx') return id;
              if (id === './tla.js' || id === './lib.js') {
                return path.resolve(import.meta.dirname, id);
              }
            },
            load(id) {
              if (id === 'virtual:jsx-pragma.jsx') {
                return [
                  '/** @jsxRuntime classic @jsx h */',
                  ...(hasStaticDefer ? ['import defer * as tla from "./tla.js";'] : []),
                  'function h(tag) { return "h:" + tag; }',
                  'export const load = () => import.defer("./lib.js");',
                  ...(hasStaticDefer ? ['export { tla };'] : []),
                  'export const el = <span />;',
                ].join('\n');
              }
            },
          },
          viteBuildImportAnalysisPlugin({
            preloadCode: 'export const __vitePreload = (v) => v();',
            insertPreload: true,
            renderBuiltUrl: false,
            isRelativeBase: false,
          }),
        ],
      });
      const jsxOut = await jsxBuild.generate({ format: 'esm' });
      await jsxBuild.close();
      expect(jsxWarnings).toHaveLength(0);
      const entry = jsxOut.output.find((item) => item.type === 'chunk' && item.isEntry);
      expect(entry?.type).toBe('chunk');
      if (entry?.type === 'chunk') {
        expect(entry.code).toContain('h("span", null)');
        expect(entry.code).toContain('__vitePreload(');
      }
    }

    // Control check: when `experimental.importDefer` is off, Rolldown lowers `import.defer()`
    // to `import()`, so keeping the destructuring lift preserves tree-shaking of unused exports.
    const fallbackBuild = await rolldown({
      input: 'virtual:fallback-treeshake.js',
      onLog() {},
      plugins: [
        {
          name: 'virtual-fallback-treeshake',
          resolveId(id) {
            if (id === 'virtual:fallback-treeshake.js' || id === 'virtual:fallback-lib.js') {
              return id;
            }
          },
          load(id) {
            if (id === 'virtual:fallback-treeshake.js') {
              return `export async function load() { const { used } = await import.defer('virtual:fallback-lib.js'); return used; }`;
            }
            if (id === 'virtual:fallback-lib.js') {
              return `export const used = 'USED_EXPORT'; export const unused = 'UNUSED_EXPORT';`;
            }
          },
        },
        viteBuildImportAnalysisPlugin({
          preloadCode: 'export const __vitePreload = (v) => v();',
          insertPreload: true,
          renderBuiltUrl: false,
          isRelativeBase: false,
        }),
      ],
    });
    const fallbackOut = await fallbackBuild.generate({ format: 'esm' });
    await fallbackBuild.close();
    const libChunk = fallbackOut.output.find(
      (item) => item.type === 'chunk' && !item.isEntry && item.code.includes('USED_EXPORT'),
    );
    expect(libChunk?.type).toBe('chunk');
    if (libChunk?.type === 'chunk') {
      expect(libChunk.code).not.toContain('UNUSED_EXPORT');
    }
  },
});
