import { expected, load } from './main.js';

load().then((actual) => {
  const ok = actual instanceof WebAssembly.Module && actual === expected();
  if (!ok) {
    process.exitCode = 1;
    return;
  }
  console.log('ok');
});
