import assert from 'node:assert/strict';
import { load } from './dist/main.js';

assert.equal(await load(), 'LIVE');
