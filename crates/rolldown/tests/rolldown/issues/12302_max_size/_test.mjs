import assert from 'node:assert/strict';

const main1 = await import('./dist/main1.js');
const main2 = await import('./dist/main2.js');
const main3 = await import('./dist/main3.js');

assert.equal(main1.result, 'af');
assert.equal(main2.result, 'cxbf');
assert.equal(main3.result, 'xbf edgbf');
