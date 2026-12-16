import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';

const dist = new URL('./dist/', import.meta.url);
const chunksLoaded = [];
registerHooks({
  load(url, context, nextLoad) {
    const loaded = nextLoad(url, context);
    if (url.startsWith(dist.href)) chunksLoaded.push(String(loaded.source));
    return loaded;
  },
});

const { loadDirect, loadIndirect, loadRoute, startupIcons } = await import('./dist/main.js');
const startup = chunksLoaded.join('\n');
assert.match(startup, /startup-direct\.js/);
assert.match(startup, /startup-indirect\.js/);
assert.doesNotMatch(startup, /lazy-(direct|indirect)\.js/);
assert.deepEqual(startupIcons, ['startup direct', 'startup indirect']);

chunksLoaded.length = 0;
assert.deepEqual((await loadRoute()).default, ['lazy direct', 'lazy indirect']);
const route = chunksLoaded.join('\n');
assert.match(route, /lazy-direct\.js/);
assert.match(route, /lazy-indirect\.js/);
assert.equal((await loadDirect()).lazyDirect(), 'lazy direct');
assert.equal((await loadIndirect()).lazyIndirect(), 'lazy indirect');
