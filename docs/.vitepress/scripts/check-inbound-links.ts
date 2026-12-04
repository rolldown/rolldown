import { readFile } from 'node:fs/promises';

// These fragments are published in Rolldown diagnostics and Vite's guides.
// VitePress cannot check links whose source is outside the site.
const inboundLinks = {
  'apis/plugin-api': ['conventions', 'sequential-hook-execution'],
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
