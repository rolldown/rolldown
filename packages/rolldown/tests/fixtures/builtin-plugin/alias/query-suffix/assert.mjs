// @ts-nocheck
import assert from 'node:assert';
import url from './dist/main';

// The exact `pkg/css/sub` alias must win over the shorter `pkg/css`
// parent alias even with a `?url` query suffix.
assert.ok(url.endsWith('sub.css?url'), url);
assert.ok(!url.includes('all.css'), url);
