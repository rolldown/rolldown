import 'lib';
import { read } from './a.mjs';
import assert from 'node:assert/strict';

assert.equal(read(), 1);
