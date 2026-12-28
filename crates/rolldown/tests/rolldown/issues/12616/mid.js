import * as edge from './edge.js';

export function serverOnly() {
  return edge.nsUnused;
}

export const client = 'ok';
