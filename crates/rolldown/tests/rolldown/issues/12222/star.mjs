import * as site from './star-site.mjs';
import './star-after.mjs';
import value from 'lib/star.js';
import assert from 'node:assert/strict';

assert.deepEqual([value, Reflect.get(site, 'marker')], ['seeded', 1]);
