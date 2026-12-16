import assert from 'node:assert';
import './setup.cjs';
import './reader.cjs';
import config from './config.cjs';
import { x as readOnly } from './read_only.cjs';

assert.strictEqual(config.apiUrl, 'https://api.example.com');
assert.strictEqual(readOnly ? 'truthy' : 'falsy', 'truthy');
