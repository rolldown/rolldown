import { value } from './barrel.js';
globalThis.__log.push(`c:${value.id}`);
export { value };
