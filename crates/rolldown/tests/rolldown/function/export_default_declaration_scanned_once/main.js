import C from './c.js';

export default function () {
  eval('1');
  return [C, import(/* @vite-ignore */ './runtime-only.js')];
}
