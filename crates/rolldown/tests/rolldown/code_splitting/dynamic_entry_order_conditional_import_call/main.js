if (globalThis.loadZFirst) {
  await import('./z.js');
}
const { a } = await import('./a.js');

export const value = a;
