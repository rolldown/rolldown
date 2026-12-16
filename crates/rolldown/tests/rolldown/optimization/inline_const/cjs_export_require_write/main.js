import assert from 'node:assert';
import './setup.cjs';
import './reader.cjs';
import './extender.cjs';
import './forwarder.cjs';
import config from './config.cjs';
import { x as readOnly } from './read_only.cjs';
import { x as extended } from './extended.cjs';
import { x as forwarded } from './forwarded.cjs';

assert.strictEqual(config.apiUrl, 'https://api.example.com');
assert.strictEqual(readOnly ? 'truthy' : 'falsy', 'truthy');
assert.strictEqual(extended ? 'truthy' : 'falsy', 'falsy');
assert.strictEqual(forwarded ? 'truthy' : 'falsy', 'truthy');
