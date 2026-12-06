import defer * as feature from './feature.js';

export function read() {
  globalThis.__apiConfig = { base: 'https://example.com' };
  return feature.apiBase;
}
