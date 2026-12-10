import { readFile } from 'node:fs/promises';

// These fragments appear in published docs, diagnostics, and ecosystem guides.
// VitePress cannot check links whose source is outside the site.
const inboundLinks = {
  'apis/bundler-api': ['rolldown', 'build', 'watch'],
  'apis/plugin-api': [
    'conventions',
    'sequential-hook-execution',
    'build-hooks',
    'output-generation-hooks',
    'virtual-modules',
  ],
  'apis/plugin-api/hook-filters': ['composable-filters', 'combine-conditions'],
  // /guide/notable-features redirects here with its original fragment.
  'guide/features': [
    'notable-features',
    'platform-presets',
    'built-in-transforms',
    'cjs-support',
    'module-resolution',
    'define',
    'inject',
    'manual-code-splitting',
    'module-types',
    'minification',
  ],
  'guide/getting-started': ['using-plugins', 'using-the-api', 'using-the-watcher'],
  'guide/troubleshooting': [
    'warning-sourcemap-is-likely-to-be-incorrect',
    'avoid-relying-on-temporal-dead-zone-tdz-errors',
    'avoiding-direct-eval',
  ],
  'in-depth/bundling-cjs': [
    'require-external-modules',
    'ambiguous-default-import-from-cjs-modules',
  ],
  'in-depth/dead-code-elimination': [
    'pure',
    'no-side-effects',
    'marking-entire-modules-as-side-effect-free',
  ],
  'in-depth/directives': ['other-directives'],
  'apis/plugin-api/inter-plugin-communication': [
    'custom-module-meta-data',
    'custom-resolver-options',
  ],
  'apis/plugin-api/transformations': ['source-code-transformations'],
  'in-depth/automatic-code-splitting': ['respecting-execution-order-doesn-t-take-precedence'],
  'in-depth/import-attributes': ['match-the-extension', 'module-ids'],
  'in-depth/lazy-barrel-optimization': ['large-barrel-modules'],
  'in-depth/module-types': ['compile-a-worker'],
  'in-depth/native-magic-string': ['native-magicstring'],
  'in-depth/non-esm-output-formats': [
    'import-attributes',
    'import-meta',
    'well-known-import-meta-properties',
  ],
  'reference/InputOptions.checks': ['bundlertimings'],
  'reference/InputOptions.experimental': ['chunkimportmap'],
  'reference/InputOptions.input': ['input'],
  'reference/InputOptions.resolve': [
    'alias',
    'conditionnames',
    'extensions',
    'mainfields',
    'symlinks',
  ],
  'reference/InputOptions.transform': ['define', 'inject', 'target'],
  'reference/InputOptions.treeshake': ['modulesideeffects'],
  'reference/InputOptions.watch': ['oninvalidate', 'watcher'],
  'reference/Interface.Plugin': [
    'buildend',
    'buildstart',
    'closebundle',
    'load',
    'moduleparsed',
    'options',
    'resolveid',
    'transform',
  ],
  'reference/Interface.PluginContext': [
    'getmoduleinfo',
    'in-depth-type-asset',
    'in-depth-type-chunk',
  ],
  'reference/Interface.PluginContextMeta': ['rolldownversion'],
  'reference/OutputOptions.codeSplitting': ['experimentalinlinecommonchunks'],
  'reference/OutputOptions.postBanner': ['postbanner'],
  'reference/TypeAlias.CodeSplittingGroup': ['entriesaware'],
  'reference/TypeAlias.ObjectHook': ['order'],
};

for (const [path, anchors] of Object.entries(inboundLinks)) {
  const html = await readFile(new URL(`../dist/${path}.html`, import.meta.url), 'utf8');
  for (const anchor of anchors) {
    if (!html.includes(` id="${anchor}"`)) {
      throw new Error(`Missing published docs link: /${path}#${anchor}`);
    }
  }
}
