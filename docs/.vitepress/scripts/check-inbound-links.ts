import { readFile } from 'node:fs/promises';

// These fragments appear in published docs, diagnostics, and ecosystem guides.
// VitePress cannot check links whose source is outside the site.
const inboundLinks = {
  'apis/bundler-api': ['rolldown', 'build', 'watch'],
  'apis/plugin-api': ['conventions', 'sequential-hook-execution'],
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
  'guide/troubleshooting': ['warning-sourcemap-is-likely-to-be-incorrect'],
  'in-depth/bundling-cjs': ['require-external-modules'],
  'in-depth/dead-code-elimination': [
    'pure',
    'no-side-effects',
    'marking-entire-modules-as-side-effect-free',
  ],
  'in-depth/directives': ['other-directives'],
};

for (const [path, anchors] of Object.entries(inboundLinks)) {
  const html = await readFile(new URL(`../dist/${path}.html`, import.meta.url), 'utf8');
  for (const anchor of anchors) {
    if (!html.includes(` id="${anchor}"`)) {
      throw new Error(`Missing published docs link: /${path}#${anchor}`);
    }
  }
}
