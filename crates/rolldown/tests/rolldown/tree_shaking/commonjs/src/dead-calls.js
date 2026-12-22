import alias from './alias.cjs';
import * as barrel from './barrel.js';

export function dead() {
  alias.update();
  barrel.missing();
}

export const value = barrel.used;
export { get } from './getter.cjs';
export { config } from './config.cjs';
