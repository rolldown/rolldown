import { x } from './own_barrel.js';
globalThis.__log.push(`a:${x.name}`);
export { x };
