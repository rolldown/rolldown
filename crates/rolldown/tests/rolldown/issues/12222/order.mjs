import early from 'lib/early.js';
import './startup.mjs';
import './setup.mjs';
import phase from 'lib/phase.js';
import marker from 'lib/marker.js';

export function read() {
  return [early, phase, marker];
}
