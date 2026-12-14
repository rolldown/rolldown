import assert from 'node:assert';
import { calls } from './log.js';
import './lib.js';

assert.deepStrictEqual(calls, ['default', 'key', 'nested', 'export']);
