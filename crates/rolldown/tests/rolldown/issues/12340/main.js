import assert from 'node:assert/strict';
import './setup.cjs';
import config, { apiUrl as namedApiUrl, debug as namedDebug } from './config.cjs';
import * as configNs from './config.cjs';
import forwarded from './forwarded.cjs';
import barrel from './barrel.cjs';
import arrowTarget from './arrow_target.cjs';
import flags from './flags.cjs';
import unchanged from './unchanged.cjs';
import pureBarrel from './pure_barrel.cjs';

assert.equal(config.apiUrl, 'https://api.example.com');
assert.equal(config.debug, true);
assert.equal(namedApiUrl, 'https://api.example.com');
assert.equal(namedDebug, true);
assert.equal(configNs.apiUrl, 'https://api.example.com');
assert.equal(configNs.default.apiUrl, 'https://api.example.com');
assert.equal(forwarded.apiUrl, 'https://forwarded.example.com');
assert.equal(barrel.apiUrl, 'https://forwarded.example.com');
assert.equal(arrowTarget.apiUrl, 'https://arrow.example.com');

// Controls: side-effect-only require() and unexposed CJS modules (direct or DirectCjsReexport) still inline.
assert.equal(globalThis.__flagsInitCount, 1);
assert.equal(flags.debug ? 'on' : 'off', 'off');
assert.equal(unchanged.apiUrl, 'http://static.example.com');
assert.equal(pureBarrel.apiUrl, 'http://static.example.com');
