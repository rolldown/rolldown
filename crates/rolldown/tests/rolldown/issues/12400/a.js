import { value } from './barrel.js';
globalThis.__log.push(`a:${value.id}`);
export { value };
