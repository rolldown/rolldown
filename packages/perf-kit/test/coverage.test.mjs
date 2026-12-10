import { test } from 'node:test';
import assert from 'node:assert/strict';

import {
  COMPILE_HINT,
  COMPILE_HINT_MIN_PAINT_BYTES,
  compileHintLeads,
  compileHintPlacement,
} from '../lib/coverage.mjs';

test('compile hint counts only before the first token, as V8 reads it', () => {
  assert.equal(compileHintPlacement(`${COMPILE_HINT}\nexport const a = 1;`), 'leading');
  assert.equal(
    compileHintPlacement(`#!/usr/bin/env node\n/*! license */\n// banner\n${COMPILE_HINT}\nf();`),
    'leading',
  );
  assert.equal(compileHintPlacement(`"use strict";\n${COMPILE_HINT}\nf();`), 'ignored');
  assert.equal(compileHintPlacement(`f();\n${COMPILE_HINT}\n`), 'ignored');
  assert.equal(compileHintPlacement('// banner\nf();'), null);
});

test('compile hint leads: hot chunks above the floor, minus blocked chunks', () => {
  const hot = COMPILE_HINT_MIN_PAINT_BYTES * 2;
  const chunk = (file, totalBytes, paintBytes, compileHint = null) => ({
    file,
    totalBytes,
    paintBytes,
    paintRatio: paintBytes / totalBytes,
    compileHint,
  });
  const { candidates, wasted } = compileHintLeads(
    [
      chunk('main.js', hot, hot * 0.9),
      chunk('small.js', COMPILE_HINT_MIN_PAINT_BYTES / 2, COMPILE_HINT_MIN_PAINT_BYTES / 2),
      chunk('mostly-cold.js', hot * 4, hot),
      chunk('blocked.js', hot, hot * 0.9),
      chunk('hinted.js', hot, hot * 0.9, 'leading'),
      chunk('ignored.js', hot, hot * 0.9, 'ignored'),
      chunk('hinted-cold.js', hot, hot * 0.1, 'leading'),
    ],
    { blockedChunks: new Set(['blocked.js']) },
  );
  assert.deepEqual(
    candidates.map((c) => c.file),
    ['main.js', 'ignored.js'],
  );
  assert.deepEqual(
    wasted.map((c) => c.file),
    ['hinted-cold.js'],
  );
});
