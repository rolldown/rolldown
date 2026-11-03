import * as restNs from './rest.js';
// The rest element copies each other key, so each getter runs. A binding before its
// initialization throws.
export function readRest() {
  const restAlias = restNs;
  const { a, ...rest } = restAlias;
}
