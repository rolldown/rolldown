import { x } from './multi_barrel.js';
globalThis.__log.push(`c:${x.name}`);
export { x };
