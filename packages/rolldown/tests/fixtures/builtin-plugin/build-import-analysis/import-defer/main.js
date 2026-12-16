import { log } from './log.js';
import defer * as tla from './tla.js';

export { log, tla };

export const loadPlain = () => import.defer('./lib.js');

export async function loadDestructured() {
  const { foo } = await import.defer('./throwing.js');
  return foo;
}

export async function loadMember() {
  return (await import.defer('./lib.js')).getThis();
}

export async function loadThenProp() {
  return (await import.defer('./lib.js')).then;
}

export function loadThenDestructured(onRejected) {
  return import.defer('./throwing.js').then(({ foo }) => foo, onRejected);
}

export function loadThenDeferred() {
  return import.defer('./lib.js').then((m) => m);
}

export function loadNested() {
  return import.defer('./lib.js').then((m) => import.defer('./other.js').then((o) => [m, o]));
}

export async function loadDynamicSpecifier(getSpecifier) {
  return await import.defer(await getSpecifier());
}

export async function loadConstantTemplate() {
  return await import(`./${'other'}.js`);
}
