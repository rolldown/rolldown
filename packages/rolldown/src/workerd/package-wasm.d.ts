// The package's own Wasm export, which `start-default-instance.ts` imports.
declare module '@rolldown/workerd/rolldown.wasm' {
  const wasmModule: WebAssembly.Module;
  export default wasmModule;
}
