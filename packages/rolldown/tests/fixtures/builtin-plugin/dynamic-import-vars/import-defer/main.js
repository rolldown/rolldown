export { log } from './log.js';

export function loadPage(name) {
  return import.defer(`./pages/${name}.js`);
}

export function loadPageWithComments(name) {
  // oxfmt-ignore
  return import /* c1 */ . /* c2 */ defer /* c3 */ (`./pages/${name}.js`);
}

export function loadAlias(name) {
  return import.defer(`@/${name}.js`);
}

export function loadWithQuery(name) {
  return import.defer(`./pages/${name}.js?custom=1`);
}

export function loadWithAttributes(name) {
  return import.defer(`./pages/${name}.json`, { with: { type: 'json' } });
}

export function loadIgnored(name) {
  return import.defer(/* @vite-ignore */ `./pages/${name}.js`);
}

export function loadSource(name) {
  return import.source(`./wasm/${name}.wasm`);
}
