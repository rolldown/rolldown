let p = './hyper-cube.js';

await import(/* @vite-ignore */ p);

export function load(name) {
  return import(/* @vite-ignore */ name);
}
