globalThis.events = [];
let first;
try {
  await import('./loader.js');
  first = 'loaded';
} catch (error) {
  first = error.message;
}
const { readT } = await import('./reader.js');
globalThis.readT = readT;
await globalThis.loadD();
export { first };
