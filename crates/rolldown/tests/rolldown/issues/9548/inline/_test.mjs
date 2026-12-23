import assert from 'node:assert/strict';

globalThis.log = [];
const timer = setTimeout(() => {
  throw new Error('The Nitro cycle did not finish evaluating');
}, 5000);

try {
  await import('./dist/main.js');
  assert.deepEqual(log, [
    'cloudflare start',
    'dev_server_logs',
    'cloudflare end',
    'virtual_plugins',
    'internal_app',
    'public_app',
    'entry ["cloudflare","dev-server-logs"]',
    'route',
    'route 2',
  ]);
} finally {
  clearTimeout(timer);
}
