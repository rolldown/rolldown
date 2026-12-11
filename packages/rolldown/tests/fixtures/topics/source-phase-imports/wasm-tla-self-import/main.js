import.source('./add.wasm').then((wasm) => {
  if (!(wasm instanceof WebAssembly.Module)) {
    process.exitCode = 1;
    return;
  }
  console.log('outer-ok');
});
