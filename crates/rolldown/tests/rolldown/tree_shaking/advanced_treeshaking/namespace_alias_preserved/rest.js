import { readRest } from './rest_reader.js';
try {
  readRest();
} catch (error) {
  globalThis.restError = error.name;
}
export function a() {}
export let LIVE_rest = { value: 'LIVE_rest' };
