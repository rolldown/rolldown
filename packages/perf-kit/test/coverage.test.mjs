import { test } from 'node:test';
import assert from 'node:assert/strict';

import {
  COMPILE_HINT,
  COMPILE_HINT_MIN_PAINT_BYTES,
  compileHintCandidates,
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

test('compile hint candidates: un-hinted chunks running at least the floor by paint', () => {
  const floor = COMPILE_HINT_MIN_PAINT_BYTES;
  const chunk = (file, totalBytes, paintBytes, compileHint = null) => ({
    file,
    totalBytes,
    paintBytes,
    paintRatio: paintBytes / totalBytes,
    compileHint,
  });
  const candidates = compileHintCandidates([
    chunk('small.js', floor, floor / 2),
    chunk('mostly-cold.js', floor * 5, floor * 1.5),
    chunk('hot.js', floor * 2, floor * 1.8),
    chunk('hinted.js', floor * 2, floor * 1.8, 'leading'),
    chunk('ignored.js', floor * 2, floor * 1.2, 'ignored'),
  ]);
  assert.deepEqual(
    candidates.map((c) => c.file),
    ['hot.js', 'mostly-cold.js', 'ignored.js'],
  );
});
