import assert from 'node:assert';
import { cjs, pure } from './barrel/index.js';

assert.deepStrictEqual([cjs, pure], ['cjs', 'pure']);
