import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const chart = readFileSync(new URL('./dist/chart.js', import.meta.url), 'utf8');
assert.match(chart, /components\/Chart\.js/, 'Chart should stay in the lazy route chunk');

const editor = readFileSync(new URL('./dist/editor.js', import.meta.url), 'utf8');
assert.match(editor, /components\/Editor\.js/, 'Editor should stay in the lazy route chunk');
