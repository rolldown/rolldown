async function same() {
  const a = await import('./hello.js');
  const b = await import('./hello.js');
  return a === b;
}

export const result = same();
export const load = () => import('./hello.js');
export const loadOther = () => import('./other.js');
